//! Medewerkers (gecachet uit AD/Entra of handmatig) en sync_state.
use crate::{Actor, Error, Pool, Result, audit};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Ldap,
    Entra,
    Manual,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Employee {
    pub id: i64,
    pub source: Source,
    pub external_id: Option<String>,
    pub employee_number: Option<String>,
    pub name: String,
    pub email: Option<String>,
    pub department: Option<String>,
    pub preferred_lang: Option<String>,
    pub enabled: bool,
    pub removed_at: Option<String>,
    pub last_seen_at: Option<String>,
    /// Aantal openstaande uitgifte-items.
    pub open_items: i64,
}
impl Employee {
    /// Uit dienst = uitgeschakeld of verdwenen uit de bron.
    pub fn is_gone(&self) -> bool {
        !self.enabled || self.removed_at.is_some()
    }
}

/// Eén medewerker zoals de bron hem levert. None = niet meegestuurd (delta) → bestaande waarde blijft.
/// (Overgenomen uit poc/directory-sync `Row`.)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyncRow {
    pub external_id: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub department: Option<String>,
    pub employee_number: Option<String>,
    pub preferred_lang: Option<String>,
    pub enabled: Option<bool>,
    /// Graph `@removed` → removed_at zetten (nooit fysiek verwijderen).
    pub removed: bool,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SyncState {
    pub source: Source,
    pub delta_link: Option<String>,
    pub last_run_at: Option<String>,
    pub last_ok_at: Option<String>,
    pub last_error: Option<String>,
    pub last_count: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    #[default]
    Active,
    Gone,
    All,
}

macro_rules! employee_select {
    () => {
        "SELECT e.id, e.source, e.external_id, e.employee_number, e.name, e.email, e.department, e.preferred_lang, \
         e.enabled, e.removed_at, e.last_seen_at, \
         (SELECT COUNT(*) FROM issue_items ii JOIN issues i ON i.id = ii.issue_id \
           WHERE i.employee_id = e.id AND ii.returned_at IS NULL) AS open_items \
         FROM employees e "
    };
}

/// Leeg → None; anders getrimd.
fn clean(s: &Option<String>) -> Option<String> {
    s.as_deref().and_then(crate::opt)
}

/// Verwerkt een sync in één transactie (semantiek = poc/directory-sync `apply`):
/// upsert per rij (COALESCE: ontbrekend veld overschrijft niets), `removed` → removed_at,
/// `full = true` → rijen van deze bron die niet in `rows` zitten krijgen removed_at (LDAP),
/// `delta_link` wordt in dezelfde transactie opgeslagen (Entra). Terugkeer maakt removed_at weer NULL.
/// Naam ontbreekt bij een nieuwe rij → e-mail, anders external_id. Schrijft één auditregel 'employee.sync' met aantallen.
pub async fn apply_sync(
    pool: &Pool,
    source: Source,
    rows: &[SyncRow],
    full: bool,
    delta_link: Option<&str>,
) -> Result<usize> {
    if source == Source::Manual {
        return Err(Error::Invalid("error.invalid_source".into()));
    }
    let mut tx = crate::begin(pool).await?;
    let ts = crate::now();
    // Tijdelijke tabel (per verbinding): welke externe id's zaten in deze run. Betrouwbaarder dan een tijdstempel-vergelijking.
    sqlx::query("CREATE TEMP TABLE IF NOT EXISTS _sync_seen (external_id TEXT PRIMARY KEY)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM _sync_seen")
        .execute(&mut *tx)
        .await?;
    let mut removed = 0u64;
    for r in rows {
        if r.external_id.trim().is_empty() {
            continue;
        }
        if r.removed {
            // Nooit deleten; onbekende id's negeren we.
            removed += sqlx::query("UPDATE employees SET removed_at = ?3, updated_at = ?3 WHERE source = ?1 AND external_id = ?2 AND removed_at IS NULL")
                .bind(source)
                .bind(&r.external_id)
                .bind(&ts)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            sqlx::query("INSERT OR IGNORE INTO _sync_seen VALUES (?)")
                .bind(&r.external_id)
                .execute(&mut *tx)
                .await?;
            continue;
        }
        sqlx::query("INSERT OR IGNORE INTO _sync_seen VALUES (?)")
            .bind(&r.external_id)
            .execute(&mut *tx)
            .await?;
        let (name, email, dept, number, lang) = (
            clean(&r.name),
            clean(&r.email),
            clean(&r.department),
            clean(&r.employee_number),
            clean(&r.preferred_lang),
        );
        let insert_name = name
            .clone()
            .or_else(|| email.clone())
            .unwrap_or_else(|| r.external_id.clone());
        sqlx::query(
            "INSERT INTO employees (source, external_id, employee_number, name, email, department, preferred_lang, enabled, last_seen_at, removed_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, COALESCE(?8, 1), ?9, NULL, ?9, ?9) \
             ON CONFLICT(source, external_id) WHERE external_id IS NOT NULL DO UPDATE SET \
               employee_number = COALESCE(?3, employee_number), name = COALESCE(?10, name), email = COALESCE(?5, email), \
               department = COALESCE(?6, department), preferred_lang = COALESCE(?7, preferred_lang), \
               enabled = COALESCE(?8, enabled), last_seen_at = ?9, removed_at = NULL, updated_at = ?9",
        )
        .bind(source)
        .bind(&r.external_id)
        .bind(number)
        .bind(insert_name)
        .bind(email)
        .bind(dept)
        .bind(lang)
        .bind(r.enabled)
        .bind(&ts)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    if full {
        removed += sqlx::query(
            "UPDATE employees SET removed_at = ?2, updated_at = ?2 WHERE source = ?1 AND removed_at IS NULL \
             AND external_id IS NOT NULL AND external_id NOT IN (SELECT external_id FROM _sync_seen)",
        )
        .bind(source)
        .bind(&ts)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    if let Some(d) = delta_link {
        sqlx::query("INSERT INTO sync_state (source, delta_link) VALUES (?1, ?2) ON CONFLICT(source) DO UPDATE SET delta_link = ?2")
            .bind(source)
            .bind(d)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM _sync_seen")
        .execute(&mut *tx)
        .await?;
    audit::write(&mut tx, &Actor::system(), "employee.sync", "employee", None, serde_json::json!({ "source": source, "rows": rows.len(), "removed": removed, "full": full })).await?;
    tx.commit().await?;
    Ok(rows.len())
}

/// Na elke sync-poging (ook bij fout): last_run_at, en bij Ok last_ok_at + last_count, bij Err last_error.
pub async fn record_sync_result(
    pool: &Pool,
    source: Source,
    result: std::result::Result<usize, String>,
) -> Result<()> {
    if source == Source::Manual {
        return Err(Error::Invalid("error.invalid_source".into()));
    }
    let ts = crate::now();
    match result {
        Ok(n) => {
            sqlx::query(
                "INSERT INTO sync_state (source, last_run_at, last_ok_at, last_error, last_count) VALUES (?1, ?2, ?2, NULL, ?3) \
                 ON CONFLICT(source) DO UPDATE SET last_run_at = ?2, last_ok_at = ?2, last_error = NULL, last_count = ?3",
            )
            .bind(source)
            .bind(&ts)
            .bind(n as i64)
            .execute(pool)
            .await?;
        }
        Err(e) => {
            sqlx::query(
                "INSERT INTO sync_state (source, last_run_at, last_error) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(source) DO UPDATE SET last_run_at = ?2, last_error = ?3",
            )
            .bind(source)
            .bind(&ts)
            .bind(e)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}
pub async fn sync_states(pool: &Pool) -> Result<Vec<SyncState>> {
    Ok(sqlx::query_as("SELECT source, delta_link, last_run_at, last_ok_at, last_error, last_count FROM sync_state ORDER BY source")
        .fetch_all(pool)
        .await?)
}
/// Verlopen deltaLink (HTTP 410) of bronwissel: delta_link = NULL.
pub async fn reset_delta(pool: &Pool, source: Source) -> Result<()> {
    sqlx::query("UPDATE sync_state SET delta_link = NULL WHERE source = ?")
        .bind(source)
        .execute(pool)
        .await?;
    Ok(())
}

macro_rules! employee_where {
    () => {
        "WHERE (?1 IS NULL OR e.name LIKE ?1 ESCAPE '\\' OR e.email LIKE ?1 ESCAPE '\\' OR e.department LIKE ?1 ESCAPE '\\' \
            OR e.employee_number LIKE ?1 ESCAPE '\\') \
         AND (?2 = 'all' OR (?2 = 'active' AND e.enabled = 1 AND e.removed_at IS NULL) \
            OR (?2 = 'gone' AND (e.enabled = 0 OR e.removed_at IS NOT NULL))) "
    };
}

/// Zoeken (LIKE) in naam, e-mail, afdeling, personeelsnummer. Geeft (pagina, totaal).
pub async fn list(
    pool: &Pool,
    q: Option<&str>,
    show: Show,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Employee>, i64)> {
    let pattern = q.and_then(crate::opt).map(|q| crate::like(&q));
    let show = match show {
        Show::Active => "active",
        Show::Gone => "gone",
        Show::All => "all",
    };
    let total: i64 = sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM employees e ",
        employee_where!()
    ))
    .bind(&pattern)
    .bind(show)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query_as(concat!(
        employee_select!(),
        employee_where!(),
        "ORDER BY e.name COLLATE NOCASE, e.id LIMIT CASE WHEN ?3 > 0 THEN ?3 ELSE -1 END OFFSET ?4"
    ))
    .bind(&pattern)
    .bind(show)
    .bind(limit)
    .bind(offset.max(0))
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}
pub async fn get(pool: &Pool, id: i64) -> Result<Employee> {
    sqlx::query_as(concat!(employee_select!(), "WHERE e.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}
/// Uit dienst (uitgeschakeld of verdwenen) met nog openstaande items.
pub async fn gone_with_items(pool: &Pool) -> Result<Vec<Employee>> {
    Ok(sqlx::query_as(concat!(
        employee_select!(),
        "WHERE (e.enabled = 0 OR e.removed_at IS NOT NULL) AND EXISTS \
         (SELECT 1 FROM issue_items ii JOIN issues i ON i.id = ii.issue_id WHERE i.employee_id = e.id AND ii.returned_at IS NULL) \
         ORDER BY e.name COLLATE NOCASE, e.id"
    ))
    .fetch_all(pool)
    .await?)
}
pub async fn create_manual(
    pool: &Pool,
    actor: &Actor,
    name: &str,
    email: Option<&str>,
    department: Option<&str>,
    employee_number: Option<&str>,
) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("error.name_required".into()));
    }
    let (email, dept, number) = (
        email.and_then(crate::opt),
        department.and_then(crate::opt),
        employee_number.and_then(crate::opt),
    );
    let mut tx = crate::begin(pool).await?;
    let ts = crate::now();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO employees (source, name, email, department, employee_number, last_seen_at, created_at, updated_at) \
         VALUES ('manual', ?1, ?2, ?3, ?4, ?5, ?5, ?5) RETURNING id",
    )
    .bind(name)
    .bind(&email)
    .bind(&dept)
    .bind(&number)
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await?;
    audit::write(
        &mut tx,
        actor,
        "employee.create",
        "employee",
        Some(id),
        serde_json::json!({ "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
/// Voor import: zoekt op e-mail (hoofdletterongevoelig) of personeelsnummer, alleen niet-verwijderde.
pub async fn find_by_email_or_number(pool: &Pool, value: &str) -> Result<Option<Employee>> {
    let mut conn = pool.acquire().await?;
    find_conn(&mut conn, value).await
}
pub(crate) async fn find_conn(
    conn: &mut sqlx::SqliteConnection,
    value: &str,
) -> Result<Option<Employee>> {
    let v = value.trim();
    if v.is_empty() {
        return Ok(None);
    }
    Ok(sqlx::query_as(concat!(
        employee_select!(),
        "WHERE e.removed_at IS NULL AND (e.email = ?1 COLLATE NOCASE OR e.employee_number = ?1) ORDER BY e.id LIMIT 1"
    ))
    .bind(v)
    .fetch_optional(conn)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str) -> SyncRow {
        SyncRow {
            external_id: id.into(),
            name: Some(name.into()),
            ..Default::default()
        }
    }

    /// Soft-remove en terugkeer, delta laat andere rijen met rust, COALESCE houdt oude waarden, deltaLink in dezelfde transactie.
    #[tokio::test]
    async fn sync_semantics() {
        let p = crate::connect_memory().await.unwrap();
        let rows = [
            row("a", "Anna"),
            row("b", "Bob"),
            SyncRow {
                email: Some("c@x.nl".into()),
                ..row("c", "Cor")
            },
        ];
        assert_eq!(
            apply_sync(&p, Source::Ldap, &rows, true, None)
                .await
                .unwrap(),
            3
        );
        // Tweede volledige run in dezelfde seconde: c ontbreekt → verdwenen.
        apply_sync(&p, Source::Ldap, &rows[..2], true, None)
            .await
            .unwrap();
        let (all, total) = list(&p, None, Show::All, 50, 0).await.unwrap();
        assert_eq!(total, 3);
        let (act, n) = list(&p, None, Show::Active, 50, 0).await.unwrap();
        assert_eq!((n, act.len()), (2, 2));
        let (gone, _) = list(&p, None, Show::Gone, 50, 0).await.unwrap();
        assert_eq!(gone[0].name, "Cor");
        assert!(gone[0].is_gone());
        // Terugkeer: zelfde rij, geen dubbele medewerker, historie behouden.
        apply_sync(
            &p,
            Source::Ldap,
            &[SyncRow {
                external_id: "c".into(),
                ..Default::default()
            }],
            false,
            None,
        )
        .await
        .unwrap();
        let c = all.iter().find(|e| e.name == "Cor").unwrap();
        let c = get(&p, c.id).await.unwrap();
        assert!(!c.is_gone());
        assert_eq!(c.email.as_deref(), Some("c@x.nl")); // COALESCE: niet gewist
        assert_eq!(list(&p, None, Show::All, 50, 0).await.unwrap().1, 3);
        // Delta (Entra): @removed + enabled=false + deltaLink.
        let d = [
            row("e1", "Eva"),
            SyncRow {
                external_id: "e2".into(),
                name: Some("Emma".into()),
                enabled: Some(false),
                ..Default::default()
            },
            SyncRow {
                external_id: "a".into(),
                removed: true,
                ..Default::default()
            }, // andere bron: genegeerd
        ];
        apply_sync(&p, Source::Entra, &d, false, Some("https://delta/1"))
            .await
            .unwrap();
        assert_eq!(
            sync_states(&p).await.unwrap()[0].delta_link.as_deref(),
            Some("https://delta/1")
        );
        assert_eq!(list(&p, None, Show::Active, 50, 0).await.unwrap().1, 4); // Anna, Bob, Cor, Eva
        assert_eq!(get(&p, all[0].id).await.unwrap().removed_at, None); // 'a' van LDAP onaangeroerd
        reset_delta(&p, Source::Entra).await.unwrap();
        assert_eq!(sync_states(&p).await.unwrap()[0].delta_link, None);
    }

    /// Mislukte sync: cache en deltaLink intact, fout zichtbaar, last_ok_at blijft.
    #[tokio::test]
    async fn failed_sync_keeps_cache() {
        let p = crate::connect_memory().await.unwrap();
        apply_sync(&p, Source::Entra, &[row("e1", "Eva")], false, Some("dl"))
            .await
            .unwrap();
        record_sync_result(&p, Source::Entra, Ok(1)).await.unwrap();
        record_sync_result(&p, Source::Entra, Err("netwerk weg".into()))
            .await
            .unwrap();
        let s = &sync_states(&p).await.unwrap()[0];
        assert_eq!(s.last_error.as_deref(), Some("netwerk weg"));
        assert!(s.last_ok_at.is_some());
        assert_eq!(s.delta_link.as_deref(), Some("dl"));
        assert_eq!(list(&p, None, Show::Active, 50, 0).await.unwrap().1, 1);
        record_sync_result(&p, Source::Entra, Ok(2)).await.unwrap();
        assert_eq!(sync_states(&p).await.unwrap()[0].last_error, None);
    }

    #[tokio::test]
    async fn manual_search_and_lookup() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        assert!(matches!(
            create_manual(&p, &a, " ", None, None, None).await,
            Err(Error::Invalid(_))
        ));
        let id = create_manual(
            &p,
            &a,
            "Zoë de Vries",
            Some("Zoe@Firma.nl"),
            Some("Horeca"),
            Some("1042"),
        )
        .await
        .unwrap();
        create_manual(&p, &a, "Zoë de Vries", None, Some("Keuken"), Some("2043"))
            .await
            .unwrap(); // zelfde naam mag (J1)
        assert_eq!(
            list(&p, Some("zoë"), Show::Active, 50, 0).await.unwrap().1,
            2
        );
        assert_eq!(
            list(&p, Some("100%"), Show::Active, 50, 0).await.unwrap().1,
            0
        ); // % is geen wildcard
        assert_eq!(
            find_by_email_or_number(&p, "zoe@firma.NL")
                .await
                .unwrap()
                .unwrap()
                .id,
            id
        );
        assert_eq!(
            find_by_email_or_number(&p, "2043")
                .await
                .unwrap()
                .unwrap()
                .department
                .as_deref(),
            Some("Keuken")
        );
        assert!(find_by_email_or_number(&p, "").await.unwrap().is_none());
        assert!(matches!(get(&p, 999).await, Err(Error::NotFound)));
    }
}
