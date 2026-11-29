//! LDAP/AD: sync (paged search) en login-bind. Basis: poc/directory-sync.
use anyhow::{Context, Result, bail};
use db::employees::SyncRow;
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, adapters::PagedResults};
use std::time::Duration;

// ponytail: bewust geen Debug-derive: bind_password mag nooit in een log belanden.
pub(crate) struct LdapCfg {
    pub url: String,
    pub starttls: bool,
    pub insecure_skip_verify: bool,
    pub bind_dn: String,
    pub bind_password: String,
    pub base_dn: String,
    pub user_filter: String,
    pub login_format: String,
}

impl LdapCfg {
    /// Een wachtwoord over een onversleutelde verbinding sturen weigeren we (ook in tests/labs: gebruik StartTLS
    /// met `ldap.insecure_skip_verify` voor een zelfgetekend certificaat).
    pub(crate) fn require_encrypted(&self) -> Result<()> {
        if self.url.is_empty() {
            bail!("LDAP is niet ingesteld (ldap.url ontbreekt)");
        }
        let lower = self.url.to_ascii_lowercase();
        if !(lower.starts_with("ldaps://") || (lower.starts_with("ldap://") && self.starttls)) {
            bail!(
                "LDAP vereist ldaps:// of ldap:// met StartTLS; onversleuteld binden is niet toegestaan"
            );
        }
        Ok(())
    }

    fn settings(&self) -> LdapConnSettings {
        let mut s = LdapConnSettings::new()
            .set_conn_timeout(Duration::from_secs(15))
            .set_starttls(self.starttls);
        if self.insecure_skip_verify {
            s = s.set_no_tls_verify(true); // ponytail: alleen voor testen met zelfgetekend certificaat
        }
        s
    }

    async fn connect(&self) -> Result<ldap3::Ldap> {
        self.require_encrypted()?;
        let (conn, ldap) = LdapConnAsync::with_settings(self.settings(), &self.url)
            .await
            .with_context(|| format!("verbinden met {}", self.url))?;
        ldap3::drive!(conn);
        Ok(ldap)
    }
}

/// userAccountControl bit 2 (ACCOUNTDISABLE).
pub(crate) fn uac_disabled(uac: &str) -> bool {
    uac.trim()
        .parse::<u32>()
        .map(|v| v & 2 != 0)
        .unwrap_or(false)
}

/// AD objectGUID (mixed-endian bytes) → canonieke GUID-string.
pub(crate) fn guid_str(b: &[u8]) -> Option<String> {
    if b.len() != 16 {
        return None;
    }
    Some(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{}",
        b[3],
        b[2],
        b[1],
        b[0],
        b[5],
        b[4],
        b[7],
        b[6],
        b[8],
        b[9],
        b[10..]
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    ))
}

/// Eén LDAP-entry → SyncRow. Zonder geldige objectGUID: None (overslaan).
pub(crate) fn entry_to_row(e: &SearchEntry) -> Option<SyncRow> {
    let one = |k: &str| {
        e.attrs
            .get(k)
            .and_then(|v| v.first())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    // ponytail: ldap3 zet een binair attribuut dat toevallig geldige UTF-8 is bij `attrs` i.p.v. `bin_attrs`.
    let guid = e
        .bin_attrs
        .get("objectGUID")
        .and_then(|v| v.first())
        .and_then(|b| guid_str(b))
        .or_else(|| {
            e.attrs
                .get("objectGUID")
                .and_then(|v| v.first())
                .and_then(|s| guid_str(s.as_bytes()))
        })?;
    Some(SyncRow {
        external_id: guid,
        name: one("displayName").or_else(|| one("sAMAccountName")),
        email: one("mail"),
        department: one("department"),
        employee_number: one("employeeID"),
        preferred_lang: one("preferredLanguage"),
        enabled: Some(!one("userAccountControl").is_some_and(|u| uac_disabled(&u))),
        removed: false,
    })
}

/// Volledige (gepagineerde) opvraag. Pas bij een compleet resultaat Ok: een halve lijst mag nooit naar de cache.
pub(crate) async fn fetch(cfg: &LdapCfg) -> Result<Vec<SyncRow>> {
    let mut ldap = cfg.connect().await?;
    ldap.simple_bind(&cfg.bind_dn, &cfg.bind_password)
        .await
        .context("LDAP bind mislukt")?
        .success()
        .context("LDAP bind geweigerd (service-account/wachtwoord?)")?;
    let attrs = [
        "objectGUID",
        "sAMAccountName",
        "displayName",
        "mail",
        "department",
        "employeeID",
        "preferredLanguage",
        "userAccountControl",
    ];
    let mut stream = ldap
        .streaming_search_with(
            PagedResults::new(500),
            &cfg.base_dn,
            Scope::Subtree,
            &cfg.user_filter,
            attrs.to_vec(),
        )
        .await
        .context("LDAP zoeken mislukt")?;
    let mut rows = vec![];
    while let Some(e) = stream.next().await.context("LDAP zoeken afgebroken")? {
        if let Some(r) = entry_to_row(&SearchEntry::construct(e)) {
            rows.push(r);
        }
    }
    stream
        .finish()
        .await
        .success()
        .context("LDAP zoeken niet compleet afgerond")?;
    let _ = ldap.unbind().await;
    Ok(rows)
}

/// Testknop: bind met het service-account en lees de base-DN.
pub(crate) async fn test(cfg: &LdapCfg) -> Result<String> {
    let mut ldap = cfg.connect().await?;
    ldap.simple_bind(&cfg.bind_dn, &cfg.bind_password)
        .await
        .context("LDAP bind mislukt")?
        .success()
        .context("LDAP bind geweigerd (service-account/wachtwoord?)")?;
    let (found, _) = ldap
        .search(&cfg.base_dn, Scope::Base, "(objectClass=*)", vec!["1.1"])
        .await
        .context("base-DN lezen mislukt")?
        .success()
        .context("base-DN niet leesbaar")?;
    let _ = ldap.unbind().await;
    Ok(format!("bind ok, base-DN gevonden: {}", found.len() == 1))
}

/// RFC 4514-escape van een waarde in een DN (de naam is al getrimd, dus geen spatie-aan-het-eind-geval).
fn escape_dn(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for (i, c) in v.chars().enumerate() {
        if matches!(c, ',' | '+' | '"' | '\\' | '<' | '>' | ';' | '=')
            || (i == 0 && matches!(c, '#' | ' '))
        {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `ldap.login_format` met de gebruikersnaam ingevuld. Bij een DN-formaat (bevat '=') wordt de naam ge-escaped,
/// zodat `x,ou=admins` geen andere DN wordt. None = onbruikbare gebruikersnaam.
pub(crate) fn login_name(format: &str, username: &str) -> Option<String> {
    let username = username.trim();
    if username.is_empty() || username.chars().any(char::is_control) {
        return None;
    }
    let v = if format.contains('=') {
        escape_dn(username)
    } else {
        username.to_string()
    };
    Some(format.replace("{username}", &v))
}

/// Ok(true) = bind geslaagd, Ok(false) = ongeldige inloggegevens (rc 49), Err = overig.
pub(crate) async fn bind_user(cfg: &LdapCfg, username: &str, password: &str) -> Result<bool> {
    // Leeg wachtwoord = anonieme/unauthenticated bind: nooit toestaan.
    if password.is_empty() {
        return Ok(false);
    }
    let Some(name) = login_name(&cfg.login_format, username) else {
        return Ok(false);
    };
    let mut ldap = cfg.connect().await?;
    let res = ldap
        .simple_bind(&name, password)
        .await
        .context("LDAP bind: server onbereikbaar")?;
    let _ = ldap.unbind().await;
    match res.rc {
        0 => Ok(true),
        49 => Ok(false),
        rc => bail!("LDAP bind gaf resultaatcode {rc}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn uac_bit_and_guid() {
        assert!(uac_disabled("514")); // 512 + 2
        assert!(!uac_disabled("512"));
        assert!(!uac_disabled("kapot"));
        let b = [
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        assert_eq!(
            guid_str(&b).unwrap(),
            "00112233-4455-6677-8899-aabbccddeeff"
        );
        assert!(guid_str(&b[..15]).is_none());
    }

    fn entry(attrs: &[(&str, &str)], guid: Option<Vec<u8>>) -> SearchEntry {
        let mut a: HashMap<String, Vec<String>> = HashMap::new();
        for (k, v) in attrs {
            a.entry((*k).into()).or_default().push((*v).into());
        }
        let mut bin = HashMap::new();
        if let Some(g) = guid {
            bin.insert("objectGUID".to_string(), vec![g]);
        }
        SearchEntry {
            dn: "cn=x".into(),
            attrs: a,
            bin_attrs: bin,
        }
    }

    #[test]
    fn entry_mapping() {
        let g = vec![0xffu8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let r = entry_to_row(&entry(
            &[
                ("sAMAccountName", "anna"),
                ("mail", "anna@x.nl"),
                ("employeeID", "E7"),
                ("userAccountControl", "514"),
                ("preferredLanguage", "nl-NL"),
            ],
            Some(g),
        ))
        .unwrap();
        assert_eq!(r.name.as_deref(), Some("anna")); // geen displayName → sAMAccountName
        assert_eq!(r.employee_number.as_deref(), Some("E7"));
        assert_eq!(r.preferred_lang.as_deref(), Some("nl-NL"));
        assert_eq!(r.enabled, Some(false));
        assert_eq!(r.external_id, "040302ff-0605-0807-090a-0b0c0d0e0f10");
        assert!(entry_to_row(&entry(&[("mail", "x")], None)).is_none());
        // GUID die toevallig geldige UTF-8 is, staat in attrs
        let mut e = entry(&[], None);
        e.attrs
            .insert("objectGUID".into(), vec!["abcdefghijklmnop".into()]);
        assert!(entry_to_row(&e).is_some());
    }

    #[test]
    fn login_name_escapes_dn_injection() {
        assert_eq!(
            login_name("{username}@corp.local", "anna").unwrap(),
            "anna@corp.local"
        );
        assert_eq!(
            login_name("uid={username},ou=p", "a,ou=admins").unwrap(),
            "uid=a\\,ou\\=admins,ou=p"
        );
        assert!(login_name("{username}", "  ").is_none());
        assert!(login_name("{username}", "a\0b").is_none());
    }

    #[tokio::test]
    async fn empty_password_and_plaintext_refused_without_network() {
        let mut c = LdapCfg {
            url: "ldaps://127.0.0.1:1".into(),
            starttls: false,
            insecure_skip_verify: false,
            bind_dn: String::new(),
            bind_password: String::new(),
            base_dn: String::new(),
            user_filter: String::new(),
            login_format: "{username}".into(),
        };
        assert!(!bind_user(&c, "anna", "").await.unwrap());
        c.url = "ldap://127.0.0.1:1".into();
        assert!(c.require_encrypted().is_err());
        c.starttls = true;
        assert!(c.require_encrypted().is_ok());
        c.url.clear();
        assert!(c.require_encrypted().is_err());
    }
}
