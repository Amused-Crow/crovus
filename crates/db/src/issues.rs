//! Uitgifte en inname (transacties met meerdere items), plus dashboardcijfers.
use crate::{
    Actor, Error, Pool, Result,
    assets::{AssetStatus, HistoryRow},
    audit,
    documents::{DocStatus, NewDocument},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    Good,
    Damaged,
    Defective,
    /// Alleen bij inname. Asset krijgt status Lost.
    Missing,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Issue {
    pub id: i64,
    pub reference: String,
    pub employee_id: i64,
    pub employee_name: String,
    pub issued_by_name: String,
    pub issued_at: String,
    pub lang: String,
    /// "app" of "import"
    pub source: String,
    pub agreement_template_id: Option<i64>,
    pub note: String,
    pub item_count: i64,
    pub document_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct IssueItem {
    pub id: i64,
    pub issue_id: i64,
    pub issue_reference: String,
    pub issued_at: String,
    pub asset_id: i64,
    pub type_name: String,
    pub type_builtin_key: Option<String>,
    pub brand: String,
    pub model: String,
    pub serial_number: Option<String>,
    pub asset_tag: Option<String>,
    pub imei: Option<String>,
    pub condition: Condition,
    pub note: String,
    pub returned_at: Option<String>,
}

/// Item bij uitgifte; conditie Good/Damaged/Defective (Missing → Invalid).
#[derive(Debug, Clone, Deserialize)]
pub struct NewIssueItem {
    pub asset_id: i64,
    pub condition: Condition,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct NewIssue {
    /// Vooraf gemaakt met `crate::new_reference('I')`, want hij staat al op de PDF.
    pub reference: String,
    pub employee_id: i64,
    pub items: Vec<NewIssueItem>,
    pub lang: String,
    pub agreement_template_id: i64,
    pub note: String,
    /// De al gerenderde en weggeschreven PDF (status SignedScreen of Pending bij papier).
    pub document: NewDocument,
}

macro_rules! issue_select {
    () => {
        "SELECT i.id, i.reference, i.employee_id, e.name AS employee_name, i.issued_by_name, i.issued_at, i.lang, i.source, \
         i.agreement_template_id, i.note, (SELECT COUNT(*) FROM issue_items x WHERE x.issue_id = i.id) AS item_count, \
         (SELECT d.id FROM documents d WHERE d.issue_id = i.id) AS document_id \
         FROM issues i JOIN employees e ON e.id = i.employee_id "
    };
}
macro_rules! item_select {
    () => {
        "SELECT ii.id, ii.issue_id, i.reference AS issue_reference, i.issued_at, ii.asset_id, t.name AS type_name, \
         t.builtin_key AS type_builtin_key, a.brand, a.model, a.serial_number, a.asset_tag, a.imei, ii.condition, ii.note, ii.returned_at \
         FROM issue_items ii JOIN issues i ON i.id = ii.issue_id JOIN assets a ON a.id = ii.asset_id \
         JOIN asset_types t ON t.id = a.asset_type_id "
    };
}
macro_rules! return_select {
    () => {
        "SELECT r.id, r.reference, r.employee_id, e.name AS employee_name, r.received_by_name, r.returned_at, r.lang, \
         r.agreement_template_id, r.note, (SELECT COUNT(*) FROM return_items x WHERE x.return_id = r.id) AS item_count, \
         (SELECT d.id FROM documents d WHERE d.return_id = r.id) AS document_id \
         FROM returns r JOIN employees e ON e.id = r.employee_id "
    };
}

/// Voegt het document toe; alleen een nieuw document met status SignedScreen of Pending is toegestaan.
async fn insert_document(
    tx: &mut sqlx::SqliteConnection,
    issue_id: Option<i64>,
    return_id: Option<i64>,
    d: &NewDocument,
) -> Result<()> {
    if !matches!(d.status, DocStatus::SignedScreen | DocStatus::Pending)
        || d.file_path.is_empty()
        || d.sha256.len() != 64
    {
        return Err(Error::Invalid("error.invalid_document".into()));
    }
    let ts = crate::now();
    sqlx::query("INSERT INTO documents (issue_id, return_id, file_path, sha256, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)")
        .bind(issue_id)
        .bind(return_id)
        .bind(&d.file_path)
        .bind(&d.sha256)
        .bind(d.status)
        .bind(ts)
        .execute(tx)
        .await?;
    Ok(())
}

async fn employee_exists(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<()> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM employees WHERE id = ?")
        .bind(id)
        .fetch_one(tx)
        .await?;
    if n == 0 {
        Err(Error::Invalid("error.employee_not_found".into()))
    } else {
        Ok(())
    }
}

/// Eén transactie (BEGIN IMMEDIATE): per asset `UPDATE assets SET status='issued' WHERE id=? AND status='available'`
/// (0 rijen → Conflict("error.not_available") of Conflict("error.already_issued")), issue + issue_items
/// (unieke index = laatste vangnet), document, auditregel 'issue.create'. Fout = niets opgeslagen.
/// Geeft issue_id.
pub async fn create_issue(pool: &Pool, actor: &Actor, new: &NewIssue) -> Result<i64> {
    if new.items.is_empty() {
        return Err(Error::Invalid("error.no_items".into()));
    }
    let mut ids: Vec<i64> = new.items.iter().map(|i| i.asset_id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != new.items.len() || new.items.iter().any(|i| i.condition == Condition::Missing) {
        return Err(Error::Invalid("error.invalid_items".into()));
    }
    let mut tx = crate::begin(pool).await?;
    employee_exists(&mut tx, new.employee_id).await?;
    let ts = crate::now();
    for item in &new.items {
        let n = sqlx::query("UPDATE assets SET status = 'issued', updated_at = ? WHERE id = ? AND status = 'available'")
            .bind(&ts)
            .bind(item.asset_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            let st: Option<AssetStatus> =
                sqlx::query_scalar("SELECT status FROM assets WHERE id = ?")
                    .bind(item.asset_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            return Err(match st {
                None => Error::NotFound,
                Some(AssetStatus::Issued) => Error::Conflict("error.already_issued".into()),
                Some(_) => Error::Conflict("error.not_available".into()),
            });
        }
    }
    let issue_id: i64 = sqlx::query_scalar(
        "INSERT INTO issues (reference, employee_id, issued_by, issued_by_name, issued_at, lang, source, agreement_template_id, note) \
         VALUES (?, ?, ?, ?, ?, ?, 'app', ?, ?) RETURNING id",
    )
    .bind(&new.reference)
    .bind(new.employee_id)
    .bind(actor.user_id)
    .bind(&actor.username)
    .bind(&ts)
    .bind(&new.lang)
    .bind(new.agreement_template_id)
    .bind(new.note.trim())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, &[("issues.reference", "error.duplicate_reference")]))?;
    for item in &new.items {
        // De partiële unieke index is het laatste vangnet tegen een dubbele uitgifte.
        sqlx::query(
            "INSERT INTO issue_items (issue_id, asset_id, condition, note) VALUES (?, ?, ?, ?)",
        )
        .bind(issue_id)
        .bind(item.asset_id)
        .bind(item.condition)
        .bind(item.note.trim())
        .execute(&mut *tx)
        .await
        .map_err(|e| crate::unique(e, &[("issue_items.asset_id", "error.already_issued")]))?;
    }
    insert_document(&mut tx, Some(issue_id), None, &new.document)
        .await
        .map_err(|e| match e {
            Error::Sqlx(s) => {
                crate::unique(s, &[("documents.file_path", "error.duplicate_reference")])
            }
            e => e,
        })?;
    audit::write(&mut tx, actor, "issue.create", "issue", Some(issue_id), serde_json::json!({ "reference": new.reference, "employee_id": new.employee_id, "asset_ids": ids })).await?;
    tx.commit().await?;
    Ok(issue_id)
}
pub async fn get_issue(pool: &Pool, id: i64) -> Result<(Issue, Vec<IssueItem>)> {
    let issue = sqlx::query_as(concat!(issue_select!(), "WHERE i.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    let items = sqlx::query_as(concat!(
        item_select!(),
        "WHERE ii.issue_id = ? ORDER BY ii.id"
    ))
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok((issue, items))
}
/// Openstaande items van een medewerker (voor inname en detailpagina).
pub async fn open_items(pool: &Pool, employee_id: i64) -> Result<Vec<IssueItem>> {
    Ok(sqlx::query_as(concat!(
        item_select!(),
        "WHERE i.employee_id = ? AND ii.returned_at IS NULL ORDER BY ii.id"
    ))
    .bind(employee_id)
    .fetch_all(pool)
    .await?)
}
pub async fn recent_issues(pool: &Pool, limit: i64) -> Result<Vec<Issue>> {
    Ok(sqlx::query_as(concat!(
        issue_select!(),
        "ORDER BY i.issued_at DESC, i.id DESC LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

// ---------- inname ----------

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Return {
    pub id: i64,
    pub reference: String,
    pub employee_id: i64,
    pub employee_name: String,
    pub received_by_name: String,
    pub returned_at: String,
    pub lang: String,
    pub agreement_template_id: i64,
    pub note: String,
    pub item_count: i64,
    pub document_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ReturnItem {
    pub id: i64,
    pub issue_item_id: i64,
    pub asset_id: i64,
    pub type_name: String,
    pub type_builtin_key: Option<String>,
    pub brand: String,
    pub model: String,
    pub serial_number: Option<String>,
    pub asset_tag: Option<String>,
    pub condition: Condition,
    pub note: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewReturnItem {
    pub issue_item_id: i64,
    pub condition: Condition,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct NewReturn {
    pub reference: String,
    pub employee_id: i64,
    pub items: Vec<NewReturnItem>,
    pub lang: String,
    pub agreement_template_id: i64,
    pub note: String,
    pub document: NewDocument,
}

/// Eén transactie: return + return_items, issue_items.returned_at, assetstatus volgens conditie
/// (Good → Available, Damaged/Defective → Defective, Missing → Lost), document, audit 'return.create'.
/// Conflict("error.already_returned") als een item al ingenomen is; Invalid als een item niet van deze medewerker is.
pub async fn create_return(pool: &Pool, actor: &Actor, new: &NewReturn) -> Result<i64> {
    if new.items.is_empty() {
        return Err(Error::Invalid("error.no_items".into()));
    }
    let mut ids: Vec<i64> = new.items.iter().map(|i| i.issue_item_id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != new.items.len() {
        return Err(Error::Invalid("error.invalid_items".into()));
    }
    let mut tx = crate::begin(pool).await?;
    employee_exists(&mut tx, new.employee_id).await?;
    let ts = crate::now();
    let mut targets = Vec::with_capacity(new.items.len());
    for item in &new.items {
        let row: Option<(i64, i64, Option<String>)> = sqlx::query_as(
            "SELECT ii.asset_id, i.employee_id, ii.returned_at FROM issue_items ii JOIN issues i ON i.id = ii.issue_id WHERE ii.id = ?",
        )
        .bind(item.issue_item_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (asset_id, owner, returned) =
            row.ok_or_else(|| Error::Invalid("error.invalid_items".into()))?;
        if owner != new.employee_id {
            return Err(Error::Invalid("error.item_not_of_employee".into()));
        }
        if returned.is_some() {
            return Err(Error::Conflict("error.already_returned".into()));
        }
        targets.push(asset_id);
    }
    let return_id: i64 = sqlx::query_scalar(
        "INSERT INTO returns (reference, employee_id, received_by, received_by_name, returned_at, lang, agreement_template_id, note) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&new.reference)
    .bind(new.employee_id)
    .bind(actor.user_id)
    .bind(&actor.username)
    .bind(&ts)
    .bind(&new.lang)
    .bind(new.agreement_template_id)
    .bind(new.note.trim())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, &[("returns.reference", "error.duplicate_reference")]))?;
    for (item, asset_id) in new.items.iter().zip(targets) {
        sqlx::query("INSERT INTO return_items (return_id, issue_item_id, condition, note) VALUES (?, ?, ?, ?)")
            .bind(return_id)
            .bind(item.issue_item_id)
            .bind(item.condition)
            .bind(item.note.trim())
            .execute(&mut *tx)
            .await
            .map_err(|e| crate::unique(e, &[("return_items.issue_item_id", "error.already_returned")]))?;
        let n = sqlx::query(
            "UPDATE issue_items SET returned_at = ? WHERE id = ? AND returned_at IS NULL",
        )
        .bind(&ts)
        .bind(item.issue_item_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::Conflict("error.already_returned".into()));
        }
        let status = match item.condition {
            Condition::Good => AssetStatus::Available,
            Condition::Damaged | Condition::Defective => AssetStatus::Defective,
            Condition::Missing => AssetStatus::Lost,
        };
        sqlx::query("UPDATE assets SET status = ?, updated_at = ? WHERE id = ?")
            .bind(status)
            .bind(&ts)
            .bind(asset_id)
            .execute(&mut *tx)
            .await?;
    }
    insert_document(&mut tx, None, Some(return_id), &new.document)
        .await
        .map_err(|e| match e {
            Error::Sqlx(s) => {
                crate::unique(s, &[("documents.file_path", "error.duplicate_reference")])
            }
            e => e,
        })?;
    audit::write(&mut tx, actor, "return.create", "return", Some(return_id), serde_json::json!({ "reference": new.reference, "employee_id": new.employee_id, "issue_item_ids": ids })).await?;
    tx.commit().await?;
    Ok(return_id)
}
pub async fn get_return(pool: &Pool, id: i64) -> Result<(Return, Vec<ReturnItem>)> {
    let ret = sqlx::query_as(concat!(return_select!(), "WHERE r.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    let items = sqlx::query_as(
        "SELECT ri.id, ri.issue_item_id, ii.asset_id, t.name AS type_name, t.builtin_key AS type_builtin_key, a.brand, a.model, \
         a.serial_number, a.asset_tag, ri.condition, ri.note \
         FROM return_items ri JOIN issue_items ii ON ii.id = ri.issue_item_id JOIN assets a ON a.id = ii.asset_id \
         JOIN asset_types t ON t.id = a.asset_type_id WHERE ri.return_id = ? ORDER BY ri.id",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok((ret, items))
}
pub async fn recent_returns(pool: &Pool, limit: i64) -> Result<Vec<Return>> {
    Ok(sqlx::query_as(concat!(
        return_select!(),
        "ORDER BY r.returned_at DESC, r.id DESC LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// Historie van een medewerker (uitgiftes en innames per item), nieuwste eerst.
pub async fn employee_history(pool: &Pool, employee_id: i64) -> Result<Vec<HistoryRow>> {
    Ok(
        sqlx::query_as(history_sql!("i.employee_id = ?1", "r.employee_id = ?1"))
            .bind(employee_id)
            .fetch_all(pool)
            .await?,
    )
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DashboardStats {
    pub available: i64,
    pub issued: i64,
    pub defective: i64,
    pub retired: i64,
    pub lost: i64,
    pub gone_with_items: i64,
    /// Documenten met status 'pending' (geprint, nog niet als getekend gemarkeerd).
    pub documents_pending: i64,
}
pub async fn dashboard(pool: &Pool) -> Result<DashboardStats> {
    let mut s = DashboardStats::default();
    let counts: Vec<(AssetStatus, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM assets GROUP BY status")
            .fetch_all(pool)
            .await?;
    for (st, n) in counts {
        match st {
            AssetStatus::Available => s.available = n,
            AssetStatus::Issued => s.issued = n,
            AssetStatus::Defective => s.defective = n,
            AssetStatus::Retired => s.retired = n,
            AssetStatus::Lost => s.lost = n,
        }
    }
    s.gone_with_items = sqlx::query_scalar(
        "SELECT COUNT(*) FROM employees e WHERE (e.enabled = 0 OR e.removed_at IS NOT NULL) AND EXISTS \
         (SELECT 1 FROM issue_items ii JOIN issues i ON i.id = ii.issue_id WHERE i.employee_id = e.id AND ii.returned_at IS NULL)",
    )
    .fetch_one(pool)
    .await?;
    s.documents_pending =
        sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE status = 'pending'")
            .fetch_one(pool)
            .await?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assets,
        documents::{self, AgreementKind},
        employees,
    };

    struct Fx {
        pool: Pool,
        actor: Actor,
        tpl: i64,
    }
    async fn fx_on(pool: Pool) -> Fx {
        documents::ensure_builtin_agreement(
            &pool,
            AgreementKind::Issue,
            "en",
            "Standard",
            "# Tekst",
        )
        .await
        .unwrap();
        let tpl = documents::active_agreement(&pool, AgreementKind::Issue, "en")
            .await
            .unwrap()
            .id;
        Fx {
            pool,
            actor: Actor {
                user_id: None,
                username: "uitgever".into(),
            },
            tpl,
        }
    }
    async fn fx() -> Fx {
        fx_on(crate::connect_memory().await.unwrap()).await
    }
    async fn asset(f: &Fx, serial: &str) -> i64 {
        let i = assets::AssetInput {
            asset_type_id: 1,
            brand: "Dell".into(),
            serial_number: serial.into(),
            ..Default::default()
        };
        assets::create(&f.pool, &f.actor, &i).await.unwrap()
    }
    async fn emp(f: &Fx, name: &str) -> i64 {
        employees::create_manual(&f.pool, &f.actor, name, None, None, None)
            .await
            .unwrap()
    }
    fn doc(r: &str, status: DocStatus) -> NewDocument {
        NewDocument {
            file_path: format!("documents/2026/11/{r}.pdf"),
            sha256: "a".repeat(64),
            status,
        }
    }
    fn new_issue(f: &Fx, employee: i64, assets: &[i64]) -> NewIssue {
        let reference = crate::new_reference('I');
        NewIssue {
            document: doc(&reference, DocStatus::SignedScreen),
            reference,
            employee_id: employee,
            items: assets
                .iter()
                .map(|a| NewIssueItem {
                    asset_id: *a,
                    condition: Condition::Good,
                    note: String::new(),
                })
                .collect(),
            lang: "en".into(),
            agreement_template_id: f.tpl,
            note: String::new(),
        }
    }
    fn new_return(f: &Fx, employee: i64, items: &[(i64, Condition)]) -> NewReturn {
        let reference = crate::new_reference('R');
        NewReturn {
            document: doc(&reference, DocStatus::Pending),
            reference,
            employee_id: employee,
            items: items
                .iter()
                .map(|(i, c)| NewReturnItem {
                    issue_item_id: *i,
                    condition: *c,
                    note: String::new(),
                })
                .collect(),
            lang: "en".into(),
            agreement_template_id: f.tpl,
            note: String::new(),
        }
    }

    #[tokio::test]
    async fn issue_and_return_flow() {
        let f = fx().await;
        let (a, b, c, d) = (
            asset(&f, "A").await,
            asset(&f, "B").await,
            asset(&f, "C").await,
            asset(&f, "D").await,
        );
        let (anna, bob) = (emp(&f, "Anna").await, emp(&f, "Bob").await);
        let id = create_issue(&f.pool, &f.actor, &new_issue(&f, anna, &[a, b, c]))
            .await
            .unwrap();
        let (issue, items) = get_issue(&f.pool, id).await.unwrap();
        assert_eq!(
            (issue.item_count, items.len(), issue.employee_name.as_str()),
            (3, 3, "Anna")
        );
        assert!(issue.document_id.is_some());
        assert_eq!(
            assets::get(&f.pool, a)
                .await
                .unwrap()
                .holder_name
                .as_deref(),
            Some("Anna")
        );
        // Al uitgegeven aan A → niets veranderd voor B (ook asset d niet).
        let before = dashboard(&f.pool).await.unwrap();
        let err = create_issue(&f.pool, &f.actor, &new_issue(&f, bob, &[d, a]))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(k) if k == "error.already_issued"));
        assert_eq!(
            assets::get(&f.pool, d).await.unwrap().status,
            AssetStatus::Available
        );
        assert_eq!(dashboard(&f.pool).await.unwrap().issued, before.issued);
        assets::set_status(&f.pool, &f.actor, d, AssetStatus::Retired)
            .await
            .unwrap();
        assert!(
            matches!(create_issue(&f.pool, &f.actor, &new_issue(&f, bob, &[d])).await, Err(Error::Conflict(k)) if k == "error.not_available")
        );
        assert!(matches!(
            create_issue(&f.pool, &f.actor, &new_issue(&f, bob, &[999])).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            create_issue(&f.pool, &f.actor, &new_issue(&f, 999, &[])).await,
            Err(Error::Invalid(_))
        ));
        // Gedeeltelijke inname met verschillende condities; overige items blijven open.
        let open = open_items(&f.pool, anna).await.unwrap();
        assert_eq!(open.len(), 3);
        let r = new_return(
            &f,
            anna,
            &[
                (open[0].id, Condition::Good),
                (open[1].id, Condition::Missing),
            ],
        );
        let rid = create_return(&f.pool, &f.actor, &r).await.unwrap();
        assert_eq!(
            assets::get(&f.pool, open[0].asset_id).await.unwrap().status,
            AssetStatus::Available
        );
        assert_eq!(
            assets::get(&f.pool, open[1].asset_id).await.unwrap().status,
            AssetStatus::Lost
        );
        assert_eq!(open_items(&f.pool, anna).await.unwrap().len(), 1);
        let (ret, ritems) = get_return(&f.pool, rid).await.unwrap();
        assert_eq!((ret.item_count, ritems.len()), (2, 2));
        // Dubbele inname geweigerd; item van een ander geweigerd.
        let again = create_return(
            &f.pool,
            &f.actor,
            &new_return(&f, anna, &[(open[0].id, Condition::Good)]),
        )
        .await;
        assert!(matches!(again, Err(Error::Conflict(k)) if k == "error.already_returned"));
        let wrong = create_return(
            &f.pool,
            &f.actor,
            &new_return(&f, bob, &[(open[2].id, Condition::Good)]),
        )
        .await;
        assert!(matches!(wrong, Err(Error::Invalid(k)) if k == "error.item_not_of_employee"));
        let hist = employee_history(&f.pool, anna).await.unwrap();
        assert_eq!(hist.len(), 5); // 3 uitgiftes + 2 innames
        assert_eq!(hist[0].kind, "return");
        assert_eq!(
            assets::history(&f.pool, open[0].asset_id)
                .await
                .unwrap()
                .len(),
            2
        );
        // Defect terug → asset defect; opnieuw uitgeven kan pas na status beschikbaar.
        create_return(
            &f.pool,
            &f.actor,
            &new_return(&f, anna, &[(open[2].id, Condition::Defective)]),
        )
        .await
        .unwrap();
        assert_eq!(
            assets::get(&f.pool, open[2].asset_id).await.unwrap().status,
            AssetStatus::Defective
        );
        let s = dashboard(&f.pool).await.unwrap();
        assert_eq!(
            (
                s.available,
                s.issued,
                s.defective,
                s.lost,
                s.retired,
                s.documents_pending
            ),
            (1, 0, 1, 1, 1, 2)
        );
        assert_eq!(recent_issues(&f.pool, 5).await.unwrap().len(), 1);
        assert_eq!(recent_returns(&f.pool, 5).await.unwrap().len(), 2);
    }

    /// Mislukte uitgifte laat niets achter (alles-of-niets), ook bij een DB-fout na de statusupdates.
    #[tokio::test]
    async fn failed_issue_leaves_nothing() {
        let f = fx().await;
        let (a, b) = (asset(&f, "A").await, asset(&f, "B").await);
        let anna = emp(&f, "Anna").await;
        let mut bad = new_issue(&f, anna, &[a, b]);
        bad.document.sha256 = "kort".into(); // ongeldig document komt pas ná de statusupdates
        assert!(create_issue(&f.pool, &f.actor, &bad).await.is_err());
        let s = dashboard(&f.pool).await.unwrap();
        assert_eq!((s.available, s.issued), (2, 0));
        let n: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM issues) + (SELECT COUNT(*) FROM issue_items) + (SELECT COUNT(*) FROM documents)")
            .fetch_one(&f.pool).await.unwrap();
        assert_eq!(n, 0);
        let mut same = new_issue(&f, anna, &[a, a]);
        same.document = doc("x", DocStatus::Pending);
        assert!(matches!(
            create_issue(&f.pool, &f.actor, &same).await,
            Err(Error::Invalid(_))
        ));
        let mut missing = new_issue(&f, anna, &[a]);
        missing.items[0].condition = Condition::Missing;
        assert!(matches!(
            create_issue(&f.pool, &f.actor, &missing).await,
            Err(Error::Invalid(_))
        ));
    }

    /// I3: twee uitgevers tegelijk met hetzelfde asset → precies één slaagt (echte bestands-DB, meerdere verbindingen).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_issue_exactly_one_wins() {
        let dir = std::env::temp_dir().join(format!("crovus-db-{}", crate::new_reference('T')));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::connect(&dir.join("t.db")).await.unwrap();
        let f = fx_on(pool).await;
        let laptop = asset(&f, "L1").await;
        let (anna, bob) = (emp(&f, "Anna").await, emp(&f, "Bob").await);
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..4 {
            for e in [anna, bob] {
                let (pool, actor, n) =
                    (f.pool.clone(), f.actor.clone(), new_issue(&f, e, &[laptop]));
                set.spawn(async move { create_issue(&pool, &actor, &n).await });
            }
        }
        let mut ok = 0;
        while let Some(r) = set.join_next().await {
            match r.unwrap() {
                Ok(_) => ok += 1,
                Err(Error::Conflict(k)) => assert_eq!(k, "error.already_issued"),
                Err(e) => panic!("onverwachte fout: {e}"),
            }
        }
        assert_eq!(ok, 1);
        let open: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM issue_items WHERE returned_at IS NULL")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(open, 1);
        f.pool.close().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Het schema blokkeert zelf, ook als de app-controle zou ontbreken (statusupdate overgeslagen).
    #[tokio::test]
    async fn schema_is_last_line_of_defence() {
        let f = fx().await;
        let a = asset(&f, "A").await;
        let (anna, bob) = (emp(&f, "Anna").await, emp(&f, "Bob").await);
        create_issue(&f.pool, &f.actor, &new_issue(&f, anna, &[a]))
            .await
            .unwrap();
        sqlx::query("UPDATE assets SET status = 'available'")
            .execute(&f.pool)
            .await
            .unwrap(); // gesaboteerde status
        let err = create_issue(&f.pool, &f.actor, &new_issue(&f, bob, &[a]))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(k) if k == "error.already_issued"));
    }
}
