//! Entra ID via Microsoft Graph: delta-query met deltaLink in sync_state. Basis: poc/directory-sync.
use anyhow::{Context, Result, anyhow, bail};
use db::{
    Pool,
    employees::{Source, SyncRow},
};
use serde_json::Value;
use std::{future::Future, time::Duration};

const GRAPH: &str = "https://graph.microsoft.com/";
pub(crate) const DELTA_START: &str = "https://graph.microsoft.com/v1.0/users/delta?$select=id,displayName,mail,userPrincipalName,department,employeeId,preferredLanguage,accountEnabled";

// ponytail: bewust geen Debug-derive (client_secret).
pub(crate) struct EntraCfg {
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
}

/// Fout bij het ophalen van één Graph-pagina.
pub(crate) enum PageError {
    /// HTTP 410: deltaLink verlopen → volledige sync.
    Gone,
    Other(anyhow::Error),
}
impl From<anyhow::Error> for PageError {
    fn from(e: anyhow::Error) -> Self {
        PageError::Other(e)
    }
}

/// Eén Graph-pagina → (rijen, nextLink, deltaLink).
pub(crate) fn parse_page(v: &Value) -> (Vec<SyncRow>, Option<String>, Option<String>) {
    let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).map(String::from);
    let rows = v["value"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|u| {
                    Some(SyncRow {
                        external_id: s(u, "id").filter(|i| !i.is_empty())?,
                        name: s(u, "displayName"),
                        email: s(u, "mail").or_else(|| s(u, "userPrincipalName")),
                        department: s(u, "department"),
                        employee_number: s(u, "employeeId"),
                        preferred_lang: s(u, "preferredLanguage"),
                        enabled: u.get("accountEnabled").and_then(Value::as_bool),
                        removed: u.get("@removed").is_some(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (rows, s(v, "@odata.nextLink"), s(v, "@odata.deltaLink"))
}

/// Volgt next-links tot de deltaLink. De bearer-token gaat alleen naar Graph: een link naar een andere host wordt geweigerd.
pub(crate) async fn collect<F, Fut>(
    start: &str,
    get: &mut F,
) -> Result<(Vec<SyncRow>, String), PageError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, PageError>>,
{
    let (mut rows, mut url) = (vec![], start.to_string());
    for _ in 0..10_000 {
        if !url.starts_with(GRAPH) {
            return Err(anyhow!("Graph gaf een link buiten graph.microsoft.com").into());
        }
        let (r, next, delta) = parse_page(&get(url.clone()).await?);
        rows.extend(r);
        match (next, delta) {
            (Some(n), _) => url = n,
            (None, Some(d)) => return Ok((rows, d)),
            (None, None) => {
                return Err(anyhow!("Graph-antwoord zonder nextLink of deltaLink").into());
            }
        }
    }
    Err(anyhow!("Graph: te veel pagina's").into())
}

/// De hele Entra-sync met een injecteerbare pagina-fetcher (tests zonder netwerk).
/// Geen deltaLink → volledige run (`full`: wie niet voorkomt krijgt removed_at). 410 → reset_delta + één volledige run.
pub(crate) async fn sync_with<F, Fut>(pool: &Pool, mut get: F) -> Result<usize>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, PageError>>,
{
    let link = db::employees::sync_states(pool)
        .await?
        .into_iter()
        .find(|s| s.source == Source::Entra)
        .and_then(|s| s.delta_link)
        .filter(|l| l.starts_with(GRAPH));
    let mut full = link.is_none();
    let start = link.unwrap_or_else(|| DELTA_START.to_string());
    let (rows, delta) = match collect(&start, &mut get).await {
        Err(PageError::Gone) if !full => {
            tracing::warn!("Entra deltaLink verlopen (410), volledige sync");
            db::employees::reset_delta(pool, Source::Entra).await?;
            full = true;
            collect(DELTA_START, &mut get).await
        }
        r => r,
    }
    .map_err(|e| match e {
        PageError::Gone => anyhow!("Graph gaf 410 bij een volledige sync"),
        PageError::Other(e) => e,
    })?;
    // ponytail: een volledige run zonder één gebruiker is bijna zeker een rechtenfout; niet iedereen als "uit dienst" markeren.
    if full && rows.is_empty() {
        bail!("Graph gaf geen enkele gebruiker terug (rechten User.Read.All?); cache ongewijzigd");
    }
    Ok(db::employees::apply_sync(pool, Source::Entra, &rows, full, Some(&delta)).await?)
}

fn valid_tenant(t: &str) -> bool {
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?)
}

async fn token(http: &reqwest::Client, cfg: &EntraCfg) -> Result<String> {
    if !valid_tenant(&cfg.tenant_id) || cfg.client_id.is_empty() || cfg.client_secret.is_empty() {
        bail!("Entra is niet (volledig) ingesteld");
    }
    let tok: Value = http
        .post(format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
            cfg.tenant_id
        ))
        .form(&[
            ("grant_type", "client_credentials"),
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("scope", "https://graph.microsoft.com/.default"),
        ])
        .send()
        .await
        .context("token ophalen: netwerkfout")?
        .json()
        .await
        .context("token-antwoord onleesbaar")?;
    match tok["access_token"].as_str() {
        Some(t) => Ok(t.to_string()),
        None => bail!(
            "geen access_token: {}",
            tok["error_description"]
                .as_str()
                .unwrap_or("onbekende fout")
        ),
    }
}

async fn get_page(http: &reqwest::Client, token: &str, url: &str) -> Result<Value, PageError> {
    let resp = http
        .get(url)
        .bearer_auth(token)
        .header("Prefer", "odata.maxpagesize=500")
        .send()
        .await
        .context("Graph: netwerkfout")?;
    let status = resp.status();
    if status == reqwest::StatusCode::GONE {
        return Err(PageError::Gone);
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let msg: String = body.chars().take(300).collect();
        return Err(anyhow!("Graph gaf HTTP {status}: {msg}").into());
    }
    Ok(resp.json().await.context("Graph-antwoord onleesbaar")?)
}

pub(crate) async fn sync(pool: &Pool, cfg: &EntraCfg) -> Result<usize> {
    let http = client()?;
    let tok = token(&http, cfg).await?;
    sync_with(pool, |url| {
        let (http, tok) = (http.clone(), tok.clone());
        async move { get_page(&http, &tok, &url).await }
    })
    .await
}

/// Testknop: token + één gebruiker opvragen.
pub(crate) async fn test(cfg: &EntraCfg) -> Result<String> {
    let http = client()?;
    let tok = token(&http, cfg).await?;
    match get_page(
        &http,
        &tok,
        "https://graph.microsoft.com/v1.0/users?$top=1&$select=id",
    )
    .await
    {
        Ok(_) => Ok("token ok, gebruikers leesbaar".into()),
        Err(PageError::Gone) => bail!("onverwachte HTTP 410"),
        Err(PageError::Other(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::RefCell, collections::VecDeque};

    #[test]
    fn graph_json_mapping() {
        let v = json!({
        "@odata.nextLink": "https://graph.microsoft.com/v1.0/users/delta?$skiptoken=abc",
        "value": [
          {"id":"u1","displayName":"Anna","mail":null,"userPrincipalName":"anna@x.nl","department":"IT",
           "employeeId":"E1","preferredLanguage":"nl-NL","accountEnabled":false},
          {"id":"u2","@removed":{"reason":"deleted"}},
          {"displayName":"zonder id"}
        ]});
        let (rows, next, delta) = parse_page(&v);
        assert!(next.unwrap().contains("skiptoken") && delta.is_none());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].email.as_deref(), Some("anna@x.nl")); // mail null → UPN
        assert_eq!(rows[0].employee_number.as_deref(), Some("E1"));
        assert_eq!(rows[0].preferred_lang.as_deref(), Some("nl-NL"));
        assert_eq!(rows[0].enabled, Some(false));
        assert!(!rows[0].removed && rows[1].removed && rows[1].external_id == "u2");
        let (_, n, d) = parse_page(&json!({"value": [], "@odata.deltaLink": "D"}));
        assert!(n.is_none() && d.as_deref() == Some("D"));
    }

    /// Fetcher met vaste antwoorden per aanroep; houdt de opgevraagde URL's bij.
    type Fake = (
        RefCell<Vec<String>>,
        RefCell<VecDeque<Result<Value, PageError>>>,
    );
    fn fake(answers: Vec<Result<Value, PageError>>) -> Fake {
        (RefCell::new(vec![]), RefCell::new(answers.into()))
    }

    #[tokio::test]
    async fn collect_follows_next_to_delta_and_refuses_foreign_host() {
        let (urls, q) = fake(vec![
            Ok(json!({"value":[{"id":"a"}], "@odata.nextLink": "https://graph.microsoft.com/p2"})),
            Ok(json!({"value":[{"id":"b"}], "@odata.deltaLink": "https://graph.microsoft.com/d"})),
        ]);
        let mut get = |u: String| {
            urls.borrow_mut().push(u);
            let a = q.borrow_mut().pop_front().unwrap();
            async move { a }
        };
        let (rows, d) = collect(DELTA_START, &mut get).await.ok().unwrap();
        assert_eq!(
            (rows.len(), d.as_str()),
            (2, "https://graph.microsoft.com/d")
        );
        assert_eq!(urls.borrow().len(), 2);

        let (_, q) = fake(vec![Ok(
            json!({"value":[], "@odata.nextLink": "https://evil.example/steal"}),
        )]);
        let mut get = |_u: String| {
            let a = q.borrow_mut().pop_front().unwrap();
            async move { a }
        };
        assert!(collect(DELTA_START, &mut get).await.is_err());
    }

    #[test]
    fn tenant_validation() {
        assert!(valid_tenant("contoso.onmicrosoft.com") && valid_tenant("0c4a-12"));
        assert!(!valid_tenant("a/../b") && !valid_tenant("") && !valid_tenant("a b"));
    }
}
