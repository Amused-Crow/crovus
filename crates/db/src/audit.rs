//! Auditlog (append-only). Mutatiefuncties in deze crate schrijven hun eigen auditregel in hun transactie;
//! `record` is voor gebeurtenissen buiten de DB (inloggen mislukt, printen, download, backup).
use crate::{Actor, Pool, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AuditEntry {
    pub id: i64,
    pub at: String,
    pub user_id: Option<i64>,
    pub username: String,
    pub action: String,
    pub entity: String,
    pub entity_id: Option<i64>,
    /// JSON-tekst.
    pub details: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditFilter {
    pub entity: Option<String>,
    pub entity_id: Option<i64>,
    pub username: Option<String>,
    /// 'YYYY-MM-DD', inclusief.
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

/// `details` mag nooit wachtwoorden, secrets, tokens of handtekeningdata bevatten.
pub async fn record(
    pool: &Pool,
    actor: &Actor,
    action: &str,
    entity: &str,
    entity_id: Option<i64>,
    details: serde_json::Value,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    write(&mut conn, actor, action, entity, entity_id, details).await
}

/// Voor gebruik binnen een transactie in deze crate.
pub(crate) async fn write(
    tx: &mut sqlx::SqliteConnection,
    actor: &Actor,
    action: &str,
    entity: &str,
    entity_id: Option<i64>,
    details: serde_json::Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_log (at, user_id, username, action, entity, entity_id, details) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(crate::now())
    .bind(actor.user_id)
    .bind(&actor.username)
    .bind(action)
    .bind(entity)
    .bind(entity_id)
    .bind(details.to_string())
    .execute(&mut *tx)
    .await?;
    Ok(())
}

macro_rules! audit_where {
    () => {
        "WHERE (?1 IS NULL OR entity = ?1) AND (?2 IS NULL OR entity_id = ?2) \
         AND (?3 IS NULL OR username = ?3 COLLATE NOCASE) \
         AND (?4 IS NULL OR substr(at, 1, 10) >= ?4) AND (?5 IS NULL OR substr(at, 1, 10) <= ?5) "
    };
}

pub async fn list(pool: &Pool, filter: &AuditFilter) -> Result<(Vec<AuditEntry>, i64)> {
    let blank = |o: &Option<String>| {
        o.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let (entity, user, from, to) = (
        blank(&filter.entity),
        blank(&filter.username),
        blank(&filter.from),
        blank(&filter.to),
    );
    let total: i64 = sqlx::query_scalar(concat!("SELECT COUNT(*) FROM audit_log ", audit_where!()))
        .bind(&entity)
        .bind(filter.entity_id)
        .bind(&user)
        .bind(&from)
        .bind(&to)
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query_as(concat!(
        "SELECT id, at, user_id, username, action, entity, entity_id, details FROM audit_log ",
        audit_where!(),
        "ORDER BY id DESC LIMIT CASE WHEN ?6 > 0 THEN ?6 ELSE -1 END OFFSET ?7"
    ))
    .bind(&entity)
    .bind(filter.entity_id)
    .bind(&user)
    .bind(&from)
    .bind(&to)
    .bind(filter.limit)
    .bind(filter.offset.max(0))
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn record_list_filter_and_append_only() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor {
            user_id: Some(1),
            username: "Marc".into(),
        };
        record(
            &p,
            &a,
            "asset.create",
            "asset",
            Some(5),
            serde_json::json!({"x": 1}),
        )
        .await
        .unwrap();
        record(
            &p,
            &Actor::system(),
            "backup.run",
            "backup",
            None,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        let f = AuditFilter {
            limit: 10,
            ..Default::default()
        };
        let (rows, total) = list(&p, &f).await.unwrap();
        assert_eq!((rows.len(), total), (2, 2));
        assert_eq!(rows[0].action, "backup.run"); // nieuwste eerst
        let f = AuditFilter {
            username: Some("marc".into()),
            limit: 10,
            ..Default::default()
        };
        assert_eq!(list(&p, &f).await.unwrap().1, 1);
        let f = AuditFilter {
            from: Some("2999-01-01".into()),
            limit: 10,
            ..Default::default()
        };
        assert_eq!(list(&p, &f).await.unwrap().1, 0);
        assert!(
            sqlx::query("UPDATE audit_log SET action = 'x'")
                .execute(&p)
                .await
                .is_err()
        );
    }
}
