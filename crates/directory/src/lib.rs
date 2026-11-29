//! Eigenaar: BE2. Medewerkers uit AD/LDAP of Entra ID (Graph delta) naar de employees-cache via `db::employees`,
//! en LDAP-bind voor inloggen. Basis: poc/directory-sync (rusqlite → db-functies, sync-API → async).
//! Config komt uit de settings-tabel (SPEC §10.2), secrets via `db::settings::get_secret`.
//!
//! Uitgifte hangt nooit van de sync af: alles hier schrijft alleen via `db::employees::apply_sync` (één transactie,
//! pas ná het volledig ophalen) en `record_sync_result`; een fout laat de cache ongewijzigd.
mod entra;
mod ldap;

use anyhow::{Result, bail};
use db::{Pool, employees::Source, settings::MasterKey};
use std::{collections::BTreeMap, time::Duration};

#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncOutcome {
    pub source: Source,
    /// Aantal verwerkte rijen (LDAP: alle, Entra: wijzigingen).
    pub count: usize,
}

/// Hele sync mag niet eeuwig hangen (houdt anders de lock vast).
const SYNC_TIMEOUT: Duration = Duration::from_secs(15 * 60);
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn ldap_cfg(
    pool: &Pool,
    key: &MasterKey,
    with_service_account: bool,
) -> Result<(ldap::LdapCfg, Vec<String>)> {
    let s = db::settings::get_all(pool).await?;
    let g = |k: &str| s.get(k).cloned().unwrap_or_default();
    let password = if with_service_account {
        db::settings::get_secret(pool, key, "ldap.bind_password")
            .await?
            .unwrap_or_default()
    } else {
        String::new()
    };
    let secrets = vec![password.clone()];
    let cfg = ldap::LdapCfg {
        url: g("ldap.url").trim().to_string(),
        starttls: g("ldap.starttls") == "true",
        insecure_skip_verify: g("ldap.insecure_skip_verify") == "true",
        bind_dn: g("ldap.bind_dn"),
        bind_password: password,
        base_dn: g("ldap.base_dn"),
        user_filter: g("ldap.user_filter"),
        login_format: g("ldap.login_format"),
    };
    Ok((cfg, secrets))
}

async fn entra_cfg(pool: &Pool, key: &MasterKey) -> Result<(entra::EntraCfg, Vec<String>)> {
    let s = db::settings::get_all(pool).await?;
    let secret = db::settings::get_secret(pool, key, "entra.client_secret")
        .await?
        .unwrap_or_default();
    let cfg = entra::EntraCfg {
        tenant_id: s
            .get("entra.tenant_id")
            .cloned()
            .unwrap_or_default()
            .trim()
            .to_string(),
        client_id: s
            .get("entra.client_id")
            .cloned()
            .unwrap_or_default()
            .trim()
            .to_string(),
        client_secret: secret.clone(),
    };
    Ok((cfg, vec![secret]))
}

/// Foutmeldingen komen in de DB en de UI: geen secret erin, hoe de fout ook ontstond.
fn scrub(mut msg: String, secrets: &[String]) -> String {
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        msg = msg.replace(s.as_str(), "***");
    }
    msg
}

/// Vertaalde, nette foutsoort voor de UI (i18n-sleutel); de technische tekst gaat alleen naar het log.
/// ponytail: herkent onze eigen foutteksten op trefwoord; onbekend → `error.sync_err_other`.
pub fn error_key(detail: &str) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|w| detail.contains(w));
    // Graph 403 = token is goed, maar de app mist de applicatiemachtiging (vaak: alleen SSO-rechten).
    if has(&["Graph gaf HTTP 403"]) {
        return "error.sync_err_permission";
    }
    if has(&[
        "bind geweigerd",
        "geen access_token",
        "HTTP 401",
        "HTTP 403",
    ]) {
        "error.sync_err_auth"
    } else if has(&[
        "niet ingesteld",
        "niet toegestaan",
        "onbekende sync.source",
        "kan niet 'manual'",
        "base-DN",
    ]) {
        "error.sync_err_config"
    } else if has(&["geen enkele gebruiker"]) {
        "error.sync_err_empty"
    } else if has(&[
        "verbinden",
        "netwerk",
        "I/O",
        "time-out",
        "onbereikbaar",
        "bind mislukt",
        "zoeken",
    ]) {
        "error.sync_err_network"
    } else {
        "error.sync_err_other"
    }
}

async fn source_setting(pool: &Pool) -> Result<Option<Source>> {
    Ok(
        match db::settings::get(pool, "sync.source")
            .await?
            .as_deref()
            .unwrap_or("none")
        {
            "" | "none" => None,
            "ldap" => Some(Source::Ldap),
            "entra" => Some(Source::Entra),
            other => bail!("onbekende sync.source: {other}"),
        },
    )
}

/// Eén poging; de fouttekst is al ontdaan van secrets.
async fn sync_once(
    pool: &Pool,
    key: &MasterKey,
    source: Source,
) -> std::result::Result<usize, String> {
    let plain = |e: anyhow::Error| format!("{e:#}");
    match source {
        Source::Ldap => {
            let (cfg, secrets) = ldap_cfg(pool, key, true).await.map_err(plain)?;
            let res: Result<usize> = async {
                let rows = ldap::fetch(&cfg).await?;
                // ponytail: lege volledige lijst = bijna zeker verkeerde base_dn/filter; niet iedereen "uit dienst" zetten.
                if rows.is_empty() {
                    bail!(
                        "LDAP gaf geen enkele gebruiker terug (base_dn/filter?); cache ongewijzigd"
                    );
                }
                Ok(db::employees::apply_sync(pool, Source::Ldap, &rows, true, None).await?)
            }
            .await;
            res.map_err(|e| scrub(plain(e), &secrets))
        }
        Source::Entra => {
            let (cfg, secrets) = entra_cfg(pool, key).await.map_err(plain)?;
            entra::sync(pool, &cfg)
                .await
                .map_err(|e| scrub(plain(e), &secrets))
        }
        Source::Manual => Err("sync.source kan niet 'manual' zijn".into()),
    }
}

/// Draait één sync volgens `sync.source` (none | ldap | entra). `Ok(None)` bij 'none'.
/// Altijd `db::employees::record_sync_result` (ook bij fout). Een tweede gelijktijdige aanroep wacht niet maar
/// geeft een fout "sync al bezig" (interne tokio-Mutex, try_lock). Netwerkfout laat de cache ongewijzigd.
/// Entra HTTP 410 → `db::employees::reset_delta` en één volledige run.
pub async fn run_sync(pool: &Pool, key: &MasterKey) -> Result<Option<SyncOutcome>> {
    let Some(source) = source_setting(pool).await? else {
        return Ok(None);
    };
    let Ok(_guard) = RUNNING.try_lock() else {
        bail!("sync al bezig");
    };
    let result = match tokio::time::timeout(SYNC_TIMEOUT, sync_once(pool, key, source)).await {
        Ok(r) => r,
        Err(_) => Err("sync afgebroken: time-out".to_string()),
    };
    // Technische tekst alleen in het log; in de DB (last_error) en naar de UI gaat een i18n-sleutel (B-014).
    let result = result.map_err(|detail| {
        tracing::warn!(%detail, "sync mislukt");
        error_key(&detail).to_string()
    });
    db::employees::record_sync_result(pool, source, result.clone()).await?;
    match result {
        Ok(count) => Ok(Some(SyncOutcome { source, count })),
        Err(key) => bail!("{key}"),
    }
}

/// LDAP-bind met de gegevens van de gebruiker (`ldap.login_format`, bv. "{username}@corp.local").
/// Ok(true) = juist, Ok(false) = onjuist wachtwoord/gebruiker, Err = server onbereikbaar of LDAP niet ingesteld.
/// Leeg wachtwoord → altijd Ok(false) (anders slaagt een anonieme bind).
pub async fn authenticate(
    pool: &Pool,
    key: &MasterKey,
    username: &str,
    password: &str,
) -> Result<bool> {
    if password.is_empty() {
        return Ok(false);
    }
    let (cfg, _) = ldap_cfg(pool, key, false).await?;
    ldap::bind_user(&cfg, username, password).await
}

/// Testknop op het sync-instellingenscherm: probeert de OPGESLAGEN instellingen van `source`.
/// Ok = verbinding werkt, Err = alleen een i18n-sleutel (`error.sync_err_*`); de details staan in het log. Schrijft niets.
pub async fn test_connection(pool: &Pool, key: &MasterKey, source: Source) -> Result<()> {
    let run = async {
        let (res, secrets) = match source {
            Source::Ldap => {
                let (cfg, secrets) = ldap_cfg(pool, key, true).await?;
                (ldap::test(&cfg).await, secrets)
            }
            Source::Entra => {
                let (cfg, secrets) = entra_cfg(pool, key).await?;
                (entra::test(&cfg).await, secrets)
            }
            Source::Manual => bail!("sync.source kan niet 'manual' zijn"),
        };
        res.map(drop)
            .map_err(|e| anyhow::anyhow!(scrub(format!("{e:#}"), &secrets)))
    };
    run.await.map_err(|e| {
        let detail = format!("{e:#}");
        tracing::warn!(%detail, "verbindingstest mislukt");
        anyhow::anyhow!(error_key(&detail))
    })
}

/// Alleen voor de instellingen-handler: gelezen waarden van sync.*/ldap.*/entra.* (geen secrets).
pub async fn sync_settings(pool: &Pool) -> Result<BTreeMap<String, String>> {
    let mut all = db::settings::get_all(pool).await?;
    all.retain(|k, _| k.starts_with("sync.") || k.starts_with("ldap.") || k.starts_with("entra."));
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::employees::{Source, SyncRow};

    async fn pool() -> Pool {
        // Eigen bestand per test; db::connect doet WAL + migraties.
        let mut p = std::env::temp_dir();
        p.push(format!(
            "crovus-dir-{}-{}.db",
            std::process::id(),
            db::new_reference('T')
        ));
        db::connect(&p).await.unwrap()
    }
    fn row(id: &str, name: &str) -> SyncRow {
        SyncRow {
            external_id: id.into(),
            name: Some(name.into()),
            enabled: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn error_keys_are_translatable_and_plain() {
        for (detail, key) in [
            (
                "verbinden met ldaps://dc: I/O error: timed out",
                "error.sync_err_network",
            ),
            (
                "geen access_token: AADSTS7000215 trace 1234",
                "error.sync_err_auth",
            ),
            (
                "LDAP bind geweigerd (service-account/wachtwoord?)",
                "error.sync_err_auth",
            ),
            ("Graph gaf HTTP 403 Forbidden: ...", "error.sync_err_permission"),
            (
                "LDAP is niet ingesteld (ldap.url ontbreekt)",
                "error.sync_err_config",
            ),
            (
                "LDAP gaf geen enkele gebruiker terug (base_dn/filter?)",
                "error.sync_err_empty",
            ),
            ("sync afgebroken: time-out", "error.sync_err_network"),
            ("iets onverwachts", "error.sync_err_other"),
        ] {
            assert_eq!(error_key(detail), key, "{detail}");
        }
    }

    #[test]
    fn scrub_hides_secrets() {
        assert_eq!(
            scrub("bind met geheim123 mislukt".into(), &["geheim123".into()]),
            "bind met *** mislukt"
        );
        assert_eq!(scrub("kort ab".into(), &["ab".into()]), "kort ab"); // te kort om veilig te vervangen
    }

    #[tokio::test]
    async fn source_none_does_nothing() {
        let p = pool().await;
        let key = MasterKey::load_or_create(
            &std::env::temp_dir().join(format!("k-{}", db::new_reference('K'))),
        )
        .unwrap();
        assert!(run_sync(&p, &key).await.unwrap().is_none());
    }

    /// De vier PoC-tests, nu tegen db::employees.
    #[tokio::test]
    async fn soft_remove_and_return() {
        let p = pool().await;
        db::employees::apply_sync(&p, Source::Entra, &[row("a", "A")], false, Some("d1"))
            .await
            .unwrap();
        let gone = SyncRow {
            external_id: "a".into(),
            removed: true,
            ..Default::default()
        };
        db::employees::apply_sync(&p, Source::Entra, &[gone], false, Some("d2"))
            .await
            .unwrap();
        let (l, _) = db::employees::list(&p, None, db::employees::Show::All, 10, 0)
            .await
            .unwrap();
        assert!(l[0].removed_at.is_some() && l[0].is_gone());
        db::employees::apply_sync(&p, Source::Entra, &[row("a", "A2")], false, None)
            .await
            .unwrap();
        let (l, _) = db::employees::list(&p, None, db::employees::Show::All, 10, 0)
            .await
            .unwrap();
        assert!(l.len() == 1 && l[0].removed_at.is_none() && l[0].name == "A2");
    }

    #[tokio::test]
    async fn full_sync_marks_missing_as_gone() {
        let p = pool().await;
        db::employees::apply_sync(
            &p,
            Source::Ldap,
            &[row("a", "A"), row("b", "B")],
            true,
            None,
        )
        .await
        .unwrap();
        db::employees::apply_sync(&p, Source::Ldap, &[row("a", "A")], true, None)
            .await
            .unwrap();
        let (gone, _) = db::employees::list(&p, None, db::employees::Show::Gone, 10, 0)
            .await
            .unwrap();
        assert_eq!(
            gone.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["B"]
        );
    }

    /// Rollback zelf is getest in db (BE1); hier: een geweigerde apply en rijen zonder id laten cache + deltaLink intact.
    #[tokio::test]
    async fn rejected_apply_leaves_cache_and_delta_intact() {
        let p = pool().await;
        db::employees::apply_sync(
            &p,
            Source::Entra,
            &[row("a", "A"), row("b", "B")],
            false,
            Some("d1"),
        )
        .await
        .unwrap();
        assert!(
            db::employees::apply_sync(
                &p,
                Source::Manual,
                &[row("a", "GEWIJZIGD")],
                false,
                Some("d2")
            )
            .await
            .is_err()
        );
        db::employees::apply_sync(&p, Source::Entra, &[row("", "zonder id")], false, None)
            .await
            .unwrap();
        let (l, total) = db::employees::list(&p, None, db::employees::Show::All, 10, 0)
            .await
            .unwrap();
        assert_eq!(total, 2);
        assert!(l.iter().any(|e| e.name == "A") && l.iter().all(|e| e.name != "GEWIJZIGD"));
        let st = db::employees::sync_states(&p).await.unwrap();
        assert_eq!(st[0].delta_link.as_deref(), Some("d1"));
    }

    /// 410 op de deltaLink → reset + volledige run; wie niet meer voorkomt wordt "uit dienst", deltaLink vernieuwd.
    #[tokio::test]
    async fn delta_410_triggers_full_sync() {
        use serde_json::json;
        let p = pool().await;
        db::employees::apply_sync(
            &p,
            Source::Entra,
            &[row("a", "A"), row("b", "B")],
            false,
            Some("https://graph.microsoft.com/old"),
        )
        .await
        .unwrap();
        let calls = std::cell::RefCell::new(vec![]);
        let n = entra::sync_with(&p, |url: String| {
            calls.borrow_mut().push(url.clone());
            let r = if url.ends_with("/old") {
                Err(entra::PageError::Gone)
            } else {
                Ok(
                    json!({"value":[{"id":"a","displayName":"A","accountEnabled":true}],
                          "@odata.deltaLink":"https://graph.microsoft.com/new"}),
                )
            };
            async move { r }
        })
        .await
        .unwrap();
        assert_eq!(n, 1);
        assert_eq!(calls.borrow().len(), 2);
        let st = db::employees::sync_states(&p).await.unwrap();
        assert_eq!(
            st[0].delta_link.as_deref(),
            Some("https://graph.microsoft.com/new")
        );
        let (gone, _) = db::employees::list(&p, None, db::employees::Show::Gone, 10, 0)
            .await
            .unwrap();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].name, "B");
    }

    /// Netwerkfout halverwege: cache en deltaLink blijven zoals ze waren.
    #[tokio::test]
    async fn network_error_keeps_cache() {
        let p = pool().await;
        db::employees::apply_sync(
            &p,
            Source::Entra,
            &[row("a", "A")],
            false,
            Some("https://graph.microsoft.com/d"),
        )
        .await
        .unwrap();
        let r = entra::sync_with(&p, |_u: String| async {
            Err::<serde_json::Value, _>(entra::PageError::Other(anyhow::anyhow!("netwerk weg")))
        })
        .await;
        assert!(r.is_err());
        let st = db::employees::sync_states(&p).await.unwrap();
        assert_eq!(
            st[0].delta_link.as_deref(),
            Some("https://graph.microsoft.com/d")
        );
        assert_eq!(
            db::employees::list(&p, None, db::employees::Show::All, 10, 0)
                .await
                .unwrap()
                .1,
            1
        );
    }
}
