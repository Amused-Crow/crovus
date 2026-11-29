//! Documenten (PDF + SHA-256 + ondertekenstatus), overeenkomstteksten (per taal, met versies) en briefpapier.
use crate::{Actor, Error, Pool, Result, audit};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum DocStatus {
    /// Geprint voor handtekening op papier, nog niet bevestigd.
    Pending,
    SignedScreen,
    SignedPaper,
    SignedPaperScan,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Document {
    pub id: i64,
    pub issue_id: Option<i64>,
    pub return_id: Option<i64>,
    /// Relatief t.o.v. data_dir.
    pub file_path: String,
    pub sha256: String,
    pub status: DocStatus,
    pub scan_path: Option<String>,
    pub scan_sha256: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub reference: String,
    pub employee_id: i64,
    pub employee_name: String,
}

/// Document dat samen met een issue/return wordt opgeslagen (in dezelfde transactie).
#[derive(Debug, Clone)]
pub struct NewDocument {
    pub file_path: String,
    pub sha256: String,
    pub status: DocStatus,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DocumentFilter {
    pub status: Option<DocStatus>,
    pub employee_id: Option<i64>,
    pub limit: i64,
    pub offset: i64,
}

macro_rules! doc_select {
    () => {
        "SELECT d.id, d.issue_id, d.return_id, d.file_path, d.sha256, d.status, d.scan_path, d.scan_sha256, d.created_at, d.updated_at, \
         COALESCE(i.reference, r.reference) AS reference, e.id AS employee_id, e.name AS employee_name \
         FROM documents d LEFT JOIN issues i ON i.id = d.issue_id LEFT JOIN returns r ON r.id = d.return_id \
         JOIN employees e ON e.id = COALESCE(i.employee_id, r.employee_id) "
    };
}

pub async fn get(pool: &Pool, id: i64) -> Result<Document> {
    sqlx::query_as(concat!(doc_select!(), "WHERE d.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}

macro_rules! doc_where {
    () => {
        "WHERE (?1 IS NULL OR d.status = ?1) AND (?2 IS NULL OR e.id = ?2) "
    };
}
pub async fn list(pool: &Pool, filter: &DocumentFilter) -> Result<(Vec<Document>, i64)> {
    let total: i64 = sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM documents d LEFT JOIN issues i ON i.id = d.issue_id LEFT JOIN returns r ON r.id = d.return_id \
         JOIN employees e ON e.id = COALESCE(i.employee_id, r.employee_id) ",
        doc_where!()
    ))
    .bind(filter.status)
    .bind(filter.employee_id)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query_as(concat!(
        doc_select!(),
        doc_where!(),
        "ORDER BY d.created_at DESC, d.id DESC LIMIT CASE WHEN ?3 > 0 THEN ?3 ELSE -1 END OFFSET ?4"
    ))
    .bind(filter.status)
    .bind(filter.employee_id)
    .bind(filter.limit)
    .bind(filter.offset.max(0))
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}

async fn status_of(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<DocStatus> {
    sqlx::query_scalar("SELECT status FROM documents WHERE id = ?")
        .bind(id)
        .fetch_optional(tx)
        .await?
        .ok_or(Error::NotFound)
}

/// Pending → SignedPaper. Andere overgangen → Invalid. Audit 'document.signed_paper'.
pub async fn mark_signed_paper(pool: &Pool, actor: &Actor, id: i64) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    if status_of(&mut tx, id).await? != DocStatus::Pending {
        return Err(Error::Invalid("error.invalid_status".into()));
    }
    sqlx::query("UPDATE documents SET status = 'signed_paper', updated_at = ? WHERE id = ?")
        .bind(crate::now())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        actor,
        "document.signed_paper",
        "document",
        Some(id),
        serde_json::json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
/// Scan bij een papieren document: status → SignedPaperScan (ook vanuit Pending). Audit 'document.scan_upload'.
pub async fn attach_scan(
    pool: &Pool,
    actor: &Actor,
    id: i64,
    scan_path: &str,
    scan_sha256: &str,
) -> Result<()> {
    if scan_path.is_empty() || scan_sha256.len() != 64 {
        return Err(Error::Invalid("error.invalid_document".into()));
    }
    let mut tx = crate::begin(pool).await?;
    if !matches!(
        status_of(&mut tx, id).await?,
        DocStatus::Pending | DocStatus::SignedPaper
    ) {
        return Err(Error::Invalid("error.invalid_status".into()));
    }
    sqlx::query("UPDATE documents SET status = 'signed_paper_scan', scan_path = ?, scan_sha256 = ?, updated_at = ? WHERE id = ?")
        .bind(scan_path)
        .bind(scan_sha256)
        .bind(crate::now())
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| crate::unique(e, &[]))?;
    audit::write(
        &mut tx,
        actor,
        "document.scan_upload",
        "document",
        Some(id),
        serde_json::json!({ "sha256": scan_sha256 }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---------- overeenkomstteksten ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AgreementKind {
    Issue,
    Return,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AgreementTemplate {
    pub id: i64,
    pub kind: AgreementKind,
    pub lang: String,
    pub name: String,
    pub body: String,
    pub version: i64,
    pub is_builtin: bool,
    pub is_active: bool,
    pub created_at: String,
}

macro_rules! agr_select {
    () => {
        "SELECT id, kind, lang, name, body, version, is_builtin, is_active, created_at FROM agreement_templates "
    };
}

/// Actieve tekst voor (kind, lang); valt terug op 'en'. NotFound als ook die ontbreekt.
pub async fn active_agreement(
    pool: &Pool,
    kind: AgreementKind,
    lang: &str,
) -> Result<AgreementTemplate> {
    for l in [lang.trim().to_lowercase().as_str(), "en"] {
        let t = sqlx::query_as(concat!(
            agr_select!(),
            "WHERE kind = ? AND lang = ? AND is_active = 1"
        ))
        .bind(kind)
        .bind(l)
        .fetch_optional(pool)
        .await?;
        if let Some(t) = t {
            return Ok(t);
        }
    }
    Err(Error::NotFound)
}
pub async fn get_agreement(pool: &Pool, id: i64) -> Result<AgreementTemplate> {
    sqlx::query_as(concat!(agr_select!(), "WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}
/// Alle versies, gesorteerd op kind, lang, name, version desc.
pub async fn list_agreements(pool: &Pool) -> Result<Vec<AgreementTemplate>> {
    Ok(sqlx::query_as(concat!(
        agr_select!(),
        "ORDER BY kind, lang, name, version DESC"
    ))
    .fetch_all(pool)
    .await?)
}

async fn next_version(
    tx: &mut sqlx::SqliteConnection,
    kind: AgreementKind,
    lang: &str,
    name: &str,
) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) + 1 FROM agreement_templates WHERE kind = ? AND lang = ? AND name = ?")
        .bind(kind)
        .bind(lang)
        .bind(name)
        .fetch_one(tx)
        .await?)
}

/// Nieuwe versie (version = max+1 voor kind/lang/name) en meteen actief. Audit 'agreement.save'.
pub async fn save_agreement(
    pool: &Pool,
    actor: &Actor,
    kind: AgreementKind,
    lang: &str,
    name: &str,
    body: &str,
) -> Result<i64> {
    let (lang, name) = (lang.trim().to_lowercase(), name.trim());
    if !(2..=8).contains(&lang.len()) {
        return Err(Error::Invalid("error.invalid_lang".into()));
    }
    if name.is_empty() {
        return Err(Error::Invalid("error.name_required".into()));
    }
    if body.trim().is_empty() {
        return Err(Error::Invalid("error.body_required".into()));
    }
    let mut tx = crate::begin(pool).await?;
    let version = next_version(&mut tx, kind, &lang, name).await?;
    sqlx::query("UPDATE agreement_templates SET is_active = 0 WHERE kind = ? AND lang = ? AND is_active = 1").bind(kind).bind(&lang).execute(&mut *tx).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO agreement_templates (kind, lang, name, body, version, is_builtin, is_active, created_at, created_by) \
         VALUES (?, ?, ?, ?, ?, 0, 1, ?, ?) RETURNING id",
    )
    .bind(kind)
    .bind(&lang)
    .bind(name)
    .bind(body)
    .bind(version)
    .bind(crate::now())
    .bind(actor.user_id)
    .fetch_one(&mut *tx)
    .await?;
    audit::write(
        &mut tx,
        actor,
        "agreement.save",
        "agreement",
        Some(id),
        serde_json::json!({ "kind": kind, "lang": lang, "name": name, "version": version }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
pub async fn activate_agreement(pool: &Pool, actor: &Actor, id: i64) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let (kind, lang): (AgreementKind, String) =
        sqlx::query_as("SELECT kind, lang FROM agreement_templates WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    sqlx::query("UPDATE agreement_templates SET is_active = 0 WHERE kind = ? AND lang = ? AND is_active = 1").bind(kind).bind(&lang).execute(&mut *tx).await?;
    sqlx::query("UPDATE agreement_templates SET is_active = 1 WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        actor,
        "agreement.activate",
        "agreement",
        Some(id),
        serde_json::json!({ "kind": kind, "lang": lang }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
/// Bij start voor elk meegeleverd bestand in content/agreements: bestaat er nog geen builtin met deze body,
/// dan nieuwe builtin-versie; actief maken als er nog geen actieve is of de actieve een builtin is.
pub async fn ensure_builtin_agreement(
    pool: &Pool,
    kind: AgreementKind,
    lang: &str,
    name: &str,
    body: &str,
) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let same: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agreement_templates WHERE is_builtin = 1 AND kind = ? AND lang = ? AND name = ? AND body = ?")
        .bind(kind)
        .bind(lang)
        .bind(name)
        .bind(body)
        .fetch_one(&mut *tx)
        .await?;
    if same > 0 {
        return Ok(());
    }
    let version = next_version(&mut tx, kind, lang, name).await?;
    let active_is_custom: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agreement_templates WHERE kind = ? AND lang = ? AND is_active = 1 AND is_builtin = 0")
        .bind(kind)
        .bind(lang)
        .fetch_one(&mut *tx)
        .await?;
    let activate = active_is_custom == 0;
    if activate {
        sqlx::query("UPDATE agreement_templates SET is_active = 0 WHERE kind = ? AND lang = ? AND is_active = 1").bind(kind).bind(lang).execute(&mut *tx).await?;
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO agreement_templates (kind, lang, name, body, version, is_builtin, is_active, created_at) VALUES (?, ?, ?, ?, ?, 1, ?, ?) RETURNING id",
    )
    .bind(kind)
    .bind(lang)
    .bind(name)
    .bind(body)
    .bind(version)
    .bind(activate)
    .bind(crate::now())
    .fetch_one(&mut *tx)
    .await?;
    audit::write(
        &mut tx,
        &Actor::system(),
        "agreement.builtin",
        "agreement",
        Some(id),
        serde_json::json!({ "kind": kind, "lang": lang, "version": version }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---------- briefpapier ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum LetterheadKind {
    /// Briefpapier, pagina 1.
    First,
    /// Vervolgpapier, pagina 2+.
    Continuation,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Letterhead {
    pub kind: LetterheadKind,
    pub file_path: String,
    pub sha256: String,
    pub uploaded_at: String,
}

pub async fn letterheads(pool: &Pool) -> Result<Vec<Letterhead>> {
    Ok(
        sqlx::query_as("SELECT kind, file_path, sha256, uploaded_at FROM letterhead ORDER BY kind")
            .fetch_all(pool)
            .await?,
    )
}
/// Vervangt het huidige bestand van deze soort; geeft het oude pad terug zodat de app het na commit kan wissen.
pub async fn set_letterhead(
    pool: &Pool,
    actor: &Actor,
    kind: LetterheadKind,
    file_path: &str,
    sha256: &str,
) -> Result<Option<String>> {
    if file_path.is_empty() || sha256.len() != 64 {
        return Err(Error::Invalid("error.invalid_document".into()));
    }
    let mut tx = crate::begin(pool).await?;
    let old: Option<String> = sqlx::query_scalar("SELECT file_path FROM letterhead WHERE kind = ?")
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO letterhead (kind, file_path, sha256, uploaded_at, uploaded_by) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(kind) DO UPDATE SET file_path = ?2, sha256 = ?3, uploaded_at = ?4, uploaded_by = ?5",
    )
    .bind(kind)
    .bind(file_path)
    .bind(sha256)
    .bind(crate::now())
    .bind(actor.user_id)
    .execute(&mut *tx)
    .await?;
    audit::write(
        &mut tx,
        actor,
        "letterhead.set",
        "letterhead",
        None,
        serde_json::json!({ "kind": kind, "sha256": sha256 }),
    )
    .await?;
    tx.commit().await?;
    Ok(old.filter(|o| o != file_path))
}
pub async fn remove_letterhead(
    pool: &Pool,
    actor: &Actor,
    kind: LetterheadKind,
) -> Result<Option<String>> {
    let mut tx = crate::begin(pool).await?;
    let old: Option<String> = sqlx::query_scalar("SELECT file_path FROM letterhead WHERE kind = ?")
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
    if old.is_some() {
        sqlx::query("DELETE FROM letterhead WHERE kind = ?")
            .bind(kind)
            .execute(&mut *tx)
            .await?;
        audit::write(
            &mut tx,
            actor,
            "letterhead.remove",
            "letterhead",
            None,
            serde_json::json!({ "kind": kind }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agreements_versions_and_fallback() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        assert!(matches!(
            active_agreement(&p, AgreementKind::Issue, "nl").await,
            Err(Error::NotFound)
        ));
        ensure_builtin_agreement(&p, AgreementKind::Issue, "en", "Standard", "# English")
            .await
            .unwrap();
        ensure_builtin_agreement(&p, AgreementKind::Issue, "en", "Standard", "# English")
            .await
            .unwrap(); // idempotent
        ensure_builtin_agreement(&p, AgreementKind::Issue, "nl", "Standard", "# Nederlands")
            .await
            .unwrap();
        assert_eq!(list_agreements(&p).await.unwrap().len(), 2);
        assert_eq!(
            active_agreement(&p, AgreementKind::Issue, "de")
                .await
                .unwrap()
                .lang,
            "en"
        ); // terugval
        assert_eq!(
            active_agreement(&p, AgreementKind::Issue, "nl")
                .await
                .unwrap()
                .lang,
            "nl"
        );
        // Eigen tekst = nieuwe versie, actief; builtin-update overschrijft die niet.
        let own = save_agreement(&p, &a, AgreementKind::Issue, "nl", "Eigen", "# Eigen tekst")
            .await
            .unwrap();
        assert_eq!(
            active_agreement(&p, AgreementKind::Issue, "nl")
                .await
                .unwrap()
                .id,
            own
        );
        ensure_builtin_agreement(
            &p,
            AgreementKind::Issue,
            "nl",
            "Standard",
            "# Nederlands v2",
        )
        .await
        .unwrap();
        assert_eq!(
            active_agreement(&p, AgreementKind::Issue, "nl")
                .await
                .unwrap()
                .id,
            own
        );
        let v2 = save_agreement(
            &p,
            &a,
            AgreementKind::Issue,
            "nl",
            "Eigen",
            "# Eigen tekst 2",
        )
        .await
        .unwrap();
        assert_eq!(get_agreement(&p, v2).await.unwrap().version, 2);
        activate_agreement(&p, &a, own).await.unwrap(); // terug naar v1
        let active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agreement_templates WHERE kind='issue' AND lang='nl' AND is_active=1").fetch_one(&p).await.unwrap();
        assert_eq!(
            (
                active,
                active_agreement(&p, AgreementKind::Issue, "nl")
                    .await
                    .unwrap()
                    .id
            ),
            (1, own)
        );
        // Een versie is onveranderlijk (trigger).
        assert!(
            sqlx::query("UPDATE agreement_templates SET body = 'x' WHERE id = ?")
                .bind(own)
                .execute(&p)
                .await
                .is_err()
        );
        assert!(matches!(
            save_agreement(&p, &a, AgreementKind::Issue, "nl", "x", "  ").await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn letterhead_replace_and_remove() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        let h = "b".repeat(64);
        assert_eq!(
            set_letterhead(
                &p,
                &a,
                LetterheadKind::First,
                "letterhead/first-aaaa.pdf",
                &h
            )
            .await
            .unwrap(),
            None
        );
        let old = set_letterhead(
            &p,
            &a,
            LetterheadKind::First,
            "letterhead/first-bbbb.pdf",
            &h,
        )
        .await
        .unwrap();
        assert_eq!(old.as_deref(), Some("letterhead/first-aaaa.pdf"));
        assert_eq!(letterheads(&p).await.unwrap().len(), 1);
        assert_eq!(
            remove_letterhead(&p, &a, LetterheadKind::First)
                .await
                .unwrap()
                .as_deref(),
            Some("letterhead/first-bbbb.pdf")
        );
        assert_eq!(
            remove_letterhead(&p, &a, LetterheadKind::First)
                .await
                .unwrap(),
            None
        );
    }
}
