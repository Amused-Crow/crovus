//! Eigenaar: BE1. Alle SQL van Crovus staat in deze crate; andere crates gebruiken alleen deze functies.
//! Regels (SPEC §9): elke mutatie is één transactie (`BEGIN IMMEDIATE`) inclusief de auditregel,
//! alleen runtime-queries met bind-parameters (`sqlx::query`/`query_as` + `.bind`), geen `query!`-macro's.

// Gedeelde SQL-fragmenten (concat! werkt alleen met literals; sqlx 0.9 accepteert alleen &'static str als SQL).
// Staat vóór de modules zodat ze de macro's zien.
macro_rules! asset_select {
    () => {
        "SELECT a.id, a.asset_type_id, t.name AS type_name, t.builtin_key AS type_builtin_key, a.brand, a.model, \
         a.serial_number, a.imei, a.asset_tag, a.purchase_date, a.status, a.notes, a.created_at, a.updated_at, \
         e.id AS holder_employee_id, e.name AS holder_name \
         FROM assets a JOIN asset_types t ON t.id = a.asset_type_id \
         LEFT JOIN issue_items ii ON ii.asset_id = a.id AND ii.returned_at IS NULL \
         LEFT JOIN issues i ON i.id = ii.issue_id \
         LEFT JOIN employees e ON e.id = i.employee_id "
    };
}
/// Historie (uitgifte + inname per item); `$ci`/`$cr` zijn de WHERE-voorwaarden voor het uitgifte- resp. innamedeel, parameter ?1.
macro_rules! history_sql {
    ($ci:literal, $cr:literal) => {
        concat!(
            "SELECT i.issued_at AS at, 'issue' AS kind, i.id AS issue_id, NULL AS return_id, i.reference, i.employee_id, \
             e.name AS employee_name, ii.asset_id, \
             CASE WHEN trim(a.brand || ' ' || a.model) = '' THEN t.name ELSE trim(a.brand || ' ' || a.model) END AS asset_label, \
             ii.condition, ii.note, i.issued_by_name AS by_name, \
             (SELECT d.id FROM documents d WHERE d.issue_id = i.id) AS document_id \
             FROM issue_items ii JOIN issues i ON i.id = ii.issue_id JOIN employees e ON e.id = i.employee_id \
             JOIN assets a ON a.id = ii.asset_id JOIN asset_types t ON t.id = a.asset_type_id WHERE ",
            $ci,
            " UNION ALL \
             SELECT r.returned_at, 'return', NULL, r.id, r.reference, r.employee_id, e.name, ii.asset_id, \
             CASE WHEN trim(a.brand || ' ' || a.model) = '' THEN t.name ELSE trim(a.brand || ' ' || a.model) END, \
             ri.condition, ri.note, r.received_by_name, \
             (SELECT d.id FROM documents d WHERE d.return_id = r.id) \
             FROM return_items ri JOIN returns r ON r.id = ri.return_id JOIN issue_items ii ON ii.id = ri.issue_item_id \
             JOIN employees e ON e.id = r.employee_id JOIN assets a ON a.id = ii.asset_id \
             JOIN asset_types t ON t.id = a.asset_type_id WHERE ",
            $cr,
            " ORDER BY at DESC, kind DESC"
        )
    };
}

pub mod assets;
pub mod audit;
pub mod documents;
pub mod employees;
pub mod issues;
pub mod maintenance;
pub mod settings;
pub mod users;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::{path::Path, str::FromStr, time::Duration};

pub use sqlx::SqlitePool as Pool;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Record bestaat niet → 404.
    #[error("niet gevonden")]
    NotFound,
    /// Botsing met bestaande data (asset al uitgegeven, dubbel serienummer, item al ingenomen) → 409.
    /// De tekst is een i18n-sleutel, bv. "error.already_issued".
    #[error("conflict: {0}")]
    Conflict(String),
    /// Ongeldige invoer die de DB weigert (verplicht veld, verkeerde status) → 422. Tekst = i18n-sleutel.
    #[error("ongeldig: {0}")]
    Invalid(String),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// SQLITE_BUSY/LOCKED na de busy_timeout → de app toont 503 `error.busy`.
    pub fn is_busy(&self) -> bool {
        sqlite_code(self).is_some_and(|c| c == 5 || c == 6)
    }
    /// Schijf vol → de app toont 500 `error.disk`.
    pub fn is_disk_full(&self) -> bool {
        match self {
            Error::Io(e) => e.kind() == std::io::ErrorKind::StorageFull,
            _ => sqlite_code(self).is_some_and(|c| c == 13),
        }
    }
}
fn sqlite_code(e: &Error) -> Option<i32> {
    match e {
        // Uitgebreide codes (bv. 517) → primaire code = laagste byte.
        Error::Sqlx(sqlx::Error::Database(d)) => d.code()?.parse::<i32>().ok().map(|c| c & 0xff),
        _ => None,
    }
}

/// Transactie met een schrijflock vanaf het begin (SPEC §9.1): geen "database is locked" halverwege.
pub(crate) type Tx = sqlx::Transaction<'static, sqlx::Sqlite>;
pub(crate) async fn begin(pool: &Pool) -> Result<Tx> {
    Ok(pool.begin_with("BEGIN IMMEDIATE").await?)
}

/// Vertaalt een UNIQUE-schending naar `Conflict(sleutel)`; `map` = (stuk van de SQLite-melding, i18n-sleutel).
pub(crate) fn unique(e: sqlx::Error, map: &[(&str, &str)]) -> Error {
    if let Some(d) = e.as_database_error()
        && d.is_unique_violation()
    {
        let msg = d.message();
        if let Some((_, key)) = map.iter().find(|(m, _)| msg.contains(m)) {
            return Error::Conflict((*key).into());
        }
    }
    Error::Sqlx(e)
}

/// 'YYYY-MM-DD' met geldige maand/dag-range (de CHECK in de DB kijkt alleen naar het patroon).
pub(crate) fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && matches!(s[5..7].parse::<u8>(), Ok(1..=12))
        && matches!(s[8..10].parse::<u8>(), Ok(1..=31))
}

/// Lege/witruimte-string → None, anders de getrimde waarde.
pub(crate) fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// `%q%` voor `LIKE ? ESCAPE '\'`, met ge-escapete `%`, `_` en `\`.
pub(crate) fn like(q: &str) -> String {
    let mut s = String::from("%");
    for c in q.trim().chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
}

/// Wie een mutatie doet; komt in audit_log. Jobs gebruiken `Actor::system()`.
#[derive(Debug, Clone)]
pub struct Actor {
    pub user_id: Option<i64>,
    pub username: String,
}
impl Actor {
    pub fn system() -> Self {
        Self {
            user_id: None,
            username: "system".into(),
        }
    }
}

/// Opent (of maakt) de database, zet WAL/foreign_keys/busy_timeout/synchronous=FULL en draait de migraties.
pub async fn connect(path: &Path) -> Result<Pool> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full) // stroomuitval: geen verlies van gecommitte uitgiftes
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(15)); // ponytail: wachten i.p.v. 503 bij een korte schrijflock (B-009); formulier blijft zo behouden
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .map_err(sqlx::Error::from)?;
    Ok(pool)
}

/// Lege in-memory database met schema, voor tests (ook van andere crates). Eén verbinding: `:memory:` is per verbinding.
pub async fn connect_memory() -> Result<Pool> {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .map_err(sqlx::Error::from)?;
    Ok(pool)
}

/// Huidige tijd als UTC ISO 8601-string, zelfde formaat als de DB-defaults.
pub fn now() -> String {
    // ponytail: SQLite-defaults gebruiken strftime; in Rust volstaat SystemTime + civil-from-days (geen chrono/time nodig).
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Nieuwe referentie voor issue/return: prefix + 8 hex-tekens, bv. "I-7F3A9C21".
pub fn new_reference(prefix: char) -> String {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("OS-random niet beschikbaar");
    format!("{prefix}-{}", hex::encode_upper(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn mem() -> Pool {
        connect_memory().await.unwrap()
    }

    #[test]
    fn now_and_reference_format() {
        let n = now();
        assert_eq!(n.len(), 20, "{n}");
        assert!(n.starts_with("20") && n.ends_with('Z'));
        let r = new_reference('I');
        assert!(r.starts_with("I-") && r.len() == 10);
    }

    /// Schema laadt en de DB weigert zelf een tweede open uitgifte van hetzelfde asset.
    #[tokio::test]
    async fn schema_blocks_double_issue() {
        let p = mem().await;
        let q = |s: &'static str| sqlx::query(s);
        q("INSERT INTO assets (id, asset_type_id) VALUES (1, 1)")
            .execute(&p)
            .await
            .unwrap();
        q("INSERT INTO employees (id, source, name) VALUES (1, 'manual', 'A'), (2, 'manual', 'B')")
            .execute(&p)
            .await
            .unwrap();
        q("INSERT INTO issues (id, reference, employee_id, issued_by_name, lang, source) VALUES (1, 'I-1', 1, 'x', 'en', 'import'), (2, 'I-2', 2, 'x', 'en', 'import')")
            .execute(&p).await.unwrap();
        q("INSERT INTO issue_items (issue_id, asset_id) VALUES (1, 1)")
            .execute(&p)
            .await
            .unwrap();
        assert!(
            q("INSERT INTO issue_items (issue_id, asset_id) VALUES (2, 1)")
                .execute(&p)
                .await
                .is_err()
        );
        q("UPDATE issue_items SET returned_at = '2026-01-01T00:00:00Z' WHERE issue_id = 1")
            .execute(&p)
            .await
            .unwrap();
        q("INSERT INTO issue_items (issue_id, asset_id) VALUES (2, 1)")
            .execute(&p)
            .await
            .unwrap();
        assert!(
            q("UPDATE audit_log SET action = 'x'")
                .execute(&p)
                .await
                .is_ok()
        ); // geen rijen: trigger vuurt niet
        q("INSERT INTO audit_log (username, action, entity) VALUES ('t', 'a', 'e')")
            .execute(&p)
            .await
            .unwrap();
        assert!(
            q("UPDATE audit_log SET action = 'x'")
                .execute(&p)
                .await
                .is_err()
        );
    }
}
