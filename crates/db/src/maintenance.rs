//! Backup en bewaartermijn.
use crate::{Actor, Error, Pool, Result, audit};
use std::path::{Path, PathBuf};

const DB_PREFIX: &str = "crovus-";

/// Online backup: `VACUUM INTO '<target_dir>/crovus-<YYYYMMDD-HHMMSS>.db'`, daarna de mappen
/// `documents/` en `letterhead/` uit `data_dir` naar `<target_dir>/` kopiëren (alleen nieuwe of gewijzigde bestanden),
/// en DB-backups boven `keep` verwijderen. `secret.key` gaat bewust NIET mee (SPEC §9).
/// Audit 'backup.run' (of 'backup.failed' met foutmelding). Geeft het pad van de DB-backup.
pub async fn backup(
    pool: &Pool,
    data_dir: &Path,
    target_dir: &Path,
    keep: usize,
) -> Result<PathBuf> {
    match run_backup(pool, data_dir, target_dir, keep).await {
        Ok((path, copied)) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            audit::record(
                pool,
                &Actor::system(),
                "backup.run",
                "backup",
                None,
                serde_json::json!({ "file": name, "files_copied": copied }),
            )
            .await?;
            Ok(path)
        }
        Err(e) => {
            // Foutmelding van sqlx/io bevat paden, geen secrets.
            let _ = audit::record(
                pool,
                &Actor::system(),
                "backup.failed",
                "backup",
                None,
                serde_json::json!({ "error": e.to_string() }),
            )
            .await;
            Err(e)
        }
    }
}

async fn run_backup(
    pool: &Pool,
    data_dir: &Path,
    target_dir: &Path,
    keep: usize,
) -> Result<(PathBuf, usize)> {
    std::fs::create_dir_all(target_dir)?;
    let stamp: String = crate::now().chars().filter(char::is_ascii_digit).collect(); // 20261122101500
    let stamp = format!("{}-{}", &stamp[..8], &stamp[8..]);
    let mut final_path = target_dir.join(format!("{DB_PREFIX}{stamp}.db"));
    for n in 1.. {
        if !final_path.exists() {
            break;
        }
        final_path = target_dir.join(format!("{DB_PREFIX}{stamp}-{n}.db"));
    }
    // Eerst naar .partial: een afgebroken backup wordt nooit voor een geldige aangezien en telt niet mee bij het opruimen.
    let partial = final_path.with_extension("db.partial");
    let _ = std::fs::remove_file(&partial);
    let partial_str = partial
        .to_str()
        .ok_or_else(|| Error::Invalid("error.invalid_path".into()))?
        .to_string();
    sqlx::query("VACUUM INTO ?1")
        .bind(partial_str)
        .execute(pool)
        .await?;
    std::fs::rename(&partial, &final_path)?;

    let (data, target, keep_n) = (
        data_dir.to_path_buf(),
        target_dir.to_path_buf(),
        keep.max(1),
    );
    let copied = tokio::task::spawn_blocking(move || -> std::io::Result<usize> {
        let mut n = 0;
        for sub in ["documents", "letterhead"] {
            n += sync_dir(&data.join(sub), &target.join(sub))?;
        }
        prune(&target, keep_n)?;
        Ok(n)
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))??;
    Ok((final_path, copied))
}

/// Kopieert nieuwe of gewijzigde bestanden (andere grootte of nieuwere mtime); verwijdert nooit iets in het doel.
fn sync_dir(src: &Path, dst: &Path) -> std::io::Result<usize> {
    if !src.is_dir() {
        return Ok(0);
    }
    std::fs::create_dir_all(dst)?;
    let mut n = 0;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            n += sync_dir(&from, &to)?;
            continue;
        }
        let meta = entry.metadata()?;
        let up_to_date = std::fs::metadata(&to)
            .is_ok_and(|t| t.len() == meta.len() && t.modified().ok() >= meta.modified().ok());
        if !up_to_date {
            let tmp = to.with_extension("partial");
            std::fs::copy(&from, &tmp)?;
            std::fs::rename(&tmp, &to)?;
            n += 1;
        }
    }
    Ok(n)
}

fn prune(target: &Path, keep: usize) -> std::io::Result<()> {
    let mut dbs: Vec<_> = std::fs::read_dir(target)?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(DB_PREFIX) && n.ends_with(".db")
        })
        .map(|e| e.path())
        .collect();
    dbs.sort(); // tijdstempel in de naam → oudste eerst
    let excess = dbs.len().saturating_sub(keep);
    for old in dbs.into_iter().take(excess) {
        std::fs::remove_file(old)?;
    }
    Ok(())
}

/// Bewaartermijn: verwijdert uitgiftes/innames van medewerkers die uit dienst zijn en waarvan alles is ingenomen,
/// met laatste inname ouder dan `days` dagen; daarna zulke medewerkers zonder uitgiftes, en auditregels ouder dan `days`.
/// Geeft de relatieve paden (PDF's, scans) die de app na de commit van schijf haalt. `days = 0` = niets doen.
pub async fn purge_expired(pool: &Pool, days: i64) -> Result<Vec<String>> {
    if days <= 0 {
        return Ok(vec![]);
    }
    let mut tx = crate::begin(pool).await?;
    // Grens als tekst: nu min `days` dagen, zelfde notatie als de opgeslagen tijden.
    let cutoff: String =
        sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-' || ? || ' days')")
            .bind(days)
            .fetch_one(&mut *tx)
            .await?;
    // Medewerkers met uitgiftes: uit dienst, niets meer open, laatste inname vóór de grens.
    let employees: Vec<i64> = sqlx::query_scalar(
        "SELECT e.id FROM employees e WHERE (e.enabled = 0 OR e.removed_at IS NOT NULL) \
         AND EXISTS (SELECT 1 FROM issues i WHERE i.employee_id = e.id) \
         AND NOT EXISTS (SELECT 1 FROM issue_items ii JOIN issues i ON i.id = ii.issue_id WHERE i.employee_id = e.id AND ii.returned_at IS NULL) \
         AND (SELECT MAX(ii.returned_at) FROM issue_items ii JOIN issues i ON i.id = ii.issue_id WHERE i.employee_id = e.id) < ?",
    )
    .bind(&cutoff)
    .fetch_all(&mut *tx)
    .await?;
    let mut files: Vec<String> = Vec::new();
    for id in &employees {
        let docs: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT d.file_path, d.scan_path FROM documents d WHERE d.issue_id IN (SELECT id FROM issues WHERE employee_id = ?1) \
             OR d.return_id IN (SELECT id FROM returns WHERE employee_id = ?1)",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        for (f, s) in docs {
            files.push(f);
            files.extend(s);
        }
        // Documenten, items en return_items verdwijnen mee via ON DELETE CASCADE.
        sqlx::query("DELETE FROM returns WHERE employee_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM issues WHERE employee_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM employees WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    // Uit dienst zonder enige uitgifte of inname, al langer dan de termijn uit de bron verdwenen of uitgezet.
    let idle = sqlx::query(
        "DELETE FROM employees WHERE (enabled = 0 OR removed_at IS NOT NULL) AND COALESCE(removed_at, updated_at) < ?1 \
         AND NOT EXISTS (SELECT 1 FROM issues WHERE employee_id = employees.id) \
         AND NOT EXISTS (SELECT 1 FROM returns WHERE employee_id = employees.id)",
    )
    .bind(&cutoff)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let audit_rows = sqlx::query("DELETE FROM audit_log WHERE at < ?")
        .bind(&cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if !employees.is_empty() || idle > 0 || audit_rows > 0 {
        audit::write(
            &mut tx,
            &Actor::system(),
            "retention.purge",
            "retention",
            None,
            serde_json::json!({ "days": days, "employees_with_history": employees.len(), "employees_idle": idle, "files": files.len(), "audit_rows": audit_rows }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assets,
        documents::{self, AgreementKind, DocStatus, NewDocument},
        employees, issues,
    };

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crovus-{tag}-{}", crate::new_reference('T')));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Backup geeft een te openen DB met dezelfde data, kopieert PDF's, bewaart `keep`, en neemt secret.key niet mee.
    #[tokio::test]
    async fn backup_is_openable_and_pruned() {
        let (data, target) = (tmp("data"), tmp("bak"));
        let pool = crate::connect(&data.join("crovus.db")).await.unwrap();
        std::fs::create_dir_all(data.join("documents/2026/11")).unwrap();
        std::fs::write(data.join("documents/2026/11/I-1.pdf"), b"%PDF-1").unwrap();
        std::fs::write(data.join("secret.key"), [7u8; 32]).unwrap();
        assets::create_type(&pool, &Actor::system(), "Roeiboot")
            .await
            .unwrap();
        let mut last = PathBuf::new();
        for _ in 0..3 {
            last = backup(&pool, &data, &target, 2).await.unwrap();
        }
        let dbs: Vec<_> = std::fs::read_dir(&target)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".db"))
            .collect();
        assert_eq!(dbs.len(), 2); // keep = 2
        assert!(target.join("documents/2026/11/I-1.pdf").exists());
        assert!(!target.join("secret.key").exists());
        let copy = crate::connect(&last).await.unwrap();
        assert!(
            assets::list_types(&copy)
                .await
                .unwrap()
                .iter()
                .any(|t| t.name == "Roeiboot")
        );
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'backup.run'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(n, 3);
        copy.close().await;
        pool.close().await;
        let _ = (
            std::fs::remove_dir_all(data),
            std::fs::remove_dir_all(target),
        );
    }

    #[tokio::test]
    async fn backup_failure_is_audited() {
        let data = tmp("data");
        let pool = crate::connect(&data.join("crovus.db")).await.unwrap();
        let blocker = data.join("bestand"); // doel is een bestand, geen map
        std::fs::write(&blocker, b"x").unwrap();
        assert!(backup(&pool, &data, &blocker, 3).await.is_err());
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'backup.failed'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(n, 1);
        pool.close().await;
        let _ = std::fs::remove_dir_all(data);
    }

    /// Bewaartermijn wist alleen wat mag: uit dienst + alles ingenomen + oud genoeg.
    #[tokio::test]
    async fn purge_deletes_only_what_may_go() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        documents::ensure_builtin_agreement(&p, AgreementKind::Issue, "en", "S", "# x")
            .await
            .unwrap();
        let tpl = documents::active_agreement(&p, AgreementKind::Issue, "en")
            .await
            .unwrap()
            .id;
        let mk_emp = |n: &'static str| employees::create_manual(&p, &a, n, None, None, None);
        let (old_gone, open_gone, active, recent_gone, idle_gone) = (
            mk_emp("oud").await.unwrap(),
            mk_emp("open").await.unwrap(),
            mk_emp("actief").await.unwrap(),
            mk_emp("recent").await.unwrap(),
            mk_emp("idle").await.unwrap(),
        );
        let mut asset_ids = vec![];
        for (i, e) in [old_gone, open_gone, active, recent_gone]
            .into_iter()
            .enumerate()
        {
            let input = assets::AssetInput {
                asset_type_id: 1,
                serial_number: format!("S{i}"),
                ..Default::default()
            };
            let asset = assets::create(&p, &a, &input).await.unwrap();
            asset_ids.push(asset);
            let r = crate::new_reference('I');
            let doc = NewDocument {
                file_path: format!("documents/{r}.pdf"),
                sha256: "c".repeat(64),
                status: DocStatus::SignedScreen,
            };
            let iid = issues::create_issue(
                &p,
                &a,
                &issues::NewIssue {
                    reference: r,
                    employee_id: e,
                    lang: "en".into(),
                    agreement_template_id: tpl,
                    note: String::new(),
                    document: doc,
                    items: vec![issues::NewIssueItem {
                        asset_id: asset,
                        condition: issues::Condition::Good,
                        note: String::new(),
                    }],
                },
            )
            .await
            .unwrap();
            if e != open_gone && e != active {
                let item = issues::get_issue(&p, iid).await.unwrap().1[0].id;
                let r = crate::new_reference('R');
                let doc = NewDocument {
                    file_path: format!("documents/{r}.pdf"),
                    sha256: "d".repeat(64),
                    status: DocStatus::Pending,
                };
                issues::create_return(
                    &p,
                    &a,
                    &issues::NewReturn {
                        reference: r,
                        employee_id: e,
                        lang: "en".into(),
                        agreement_template_id: tpl,
                        note: String::new(),
                        document: doc,
                        items: vec![issues::NewReturnItem {
                            issue_item_id: item,
                            condition: issues::Condition::Good,
                            note: String::new(),
                        }],
                    },
                )
                .await
                .unwrap();
            }
        }
        // Uit dienst maken; "oud" en "idle" zijn lang geleden, "recent" net.
        sqlx::query("UPDATE employees SET enabled = 0 WHERE id IN (?, ?, ?, ?)")
            .bind(old_gone)
            .bind(open_gone)
            .bind(recent_gone)
            .bind(idle_gone)
            .execute(&p)
            .await
            .unwrap();
        sqlx::query("UPDATE employees SET updated_at = '2020-01-01T00:00:00Z' WHERE id = ?")
            .bind(idle_gone)
            .execute(&p)
            .await
            .unwrap();
        sqlx::query("UPDATE issue_items SET returned_at = '2020-01-01T00:00:00Z' WHERE returned_at IS NOT NULL AND issue_id IN (SELECT id FROM issues WHERE employee_id = ?)")
            .bind(old_gone).execute(&p).await.unwrap();
        sqlx::query("INSERT INTO audit_log (at, username, action, entity) VALUES ('2020-01-01T00:00:00Z', 'x', 'oud', 'e')").execute(&p).await.unwrap();
        assert!(purge_expired(&p, 0).await.unwrap().is_empty()); // 0 = uit
        let files = purge_expired(&p, 365).await.unwrap();
        assert_eq!(files.len(), 2); // PDF van uitgifte + inname van "oud"
        let (names, _) = (
            employees::list(&p, None, employees::Show::All, 50, 0)
                .await
                .unwrap()
                .0,
            (),
        );
        let names: Vec<_> = names.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["actief", "open", "recent"]); // oud en idle weg
        // De asset blijft bestaan en is weer beschikbaar; open items van "open" blijven.
        assert_eq!(
            assets::get(&p, asset_ids[0]).await.unwrap().status,
            assets::AssetStatus::Available
        );
        assert_eq!(issues::open_items(&p, open_gone).await.unwrap().len(), 1);
        assert_eq!(issues::open_items(&p, active).await.unwrap().len(), 1);
        let old_audit: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'oud'")
                .fetch_one(&p)
                .await
                .unwrap();
        assert_eq!(old_audit, 0);
        assert!(purge_expired(&p, 365).await.unwrap().is_empty()); // tweede keer: niets meer
    }
}
