//! Eigenaar: BE1. Achtergrondtaken in één tokio-task met een tik per minuut (SPEC §9.6):
//! sync (interval uit settings `sync.interval_minutes`, roept `directory::run_sync`), dagelijkse backup
//! (`db::maintenance::backup` op config backup.time), bewaartermijn (`db::maintenance::purge_expired`, daarna bestanden wissen),
//! verlopen sessies opruimen. Een fout in een taak wordt gelogd en geaudit en stopt de andere taken niet.
use crate::web::AppState;
use std::{
    path::{Component, Path},
    time::{Duration, Instant},
};

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        let (mut last_sync, mut last_backup_day, mut last_purge_day) = (None::<Instant>, String::new(), String::new());
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            n += 1;
            let now = jiff::Zoned::now();
            let (day, hhmm) = (now.strftime("%Y-%m-%d").to_string(), now.strftime("%H:%M").to_string());

            // Elke taak in een eigen taak: een panic (bv. in de directory-crate) stopt de lus niet.
            if sync_due(&state, last_sync).await {
                last_sync = Some(Instant::now());
                guard("sync", tokio::spawn(sync(state.clone()))).await;
            }
            if !state.cfg.backup.target_dir.is_empty() && hhmm >= state.cfg.backup.time && last_backup_day != day {
                last_backup_day = day.clone();
                guard("backup", tokio::spawn(backup(state.clone()))).await;
            }
            if hhmm.as_str() >= "03:00" && last_purge_day != day {
                last_purge_day = day.clone();
                guard("retention", tokio::spawn(retention(state.clone()))).await;
            }
            if n.is_multiple_of(60) {
                match db::users::purge_expired_sessions(&state.pool).await {
                    Ok(k) if k > 0 => tracing::debug!(k, "verlopen sessies verwijderd"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "sessies opruimen mislukt"),
                }
            }
        }
    });
}

async fn guard(name: &str, h: tokio::task::JoinHandle<()>) {
    if let Err(e) = h.await {
        tracing::error!(job = name, error = %e, "taak afgebroken");
    }
}

async fn sync_due(s: &AppState, last: Option<Instant>) -> bool {
    let source = db::settings::get(&s.pool, "sync.source").await.ok().flatten().unwrap_or_default();
    if source == "none" || source.is_empty() {
        return false;
    }
    let minutes: u64 = db::settings::get(&s.pool, "sync.interval_minutes").await.ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(60).max(1);
    last.is_none_or(|t| t.elapsed() >= Duration::from_secs(minutes * 60))
}

async fn sync(s: AppState) {
    // run_sync schrijft zelf het resultaat (last_ok/last_error) naar sync_state; hier alleen loggen.
    match directory::run_sync(&s.pool, &s.key).await {
        Ok(Some(o)) => tracing::info!(count = o.count, "sync klaar"),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %format!("{e:#}"), "sync mislukt; werkt verder op de cache"),
    }
}

/// Ook gebruikt door `crovus backup-now`.
pub async fn backup(s: AppState) {
    let b = &s.cfg.backup;
    match db::maintenance::backup(&s.pool, &s.cfg.paths.data_dir, Path::new(&b.target_dir), b.keep).await {
        Ok(p) => tracing::info!(file = %p.display(), "backup klaar"),
        Err(e) => tracing::error!(error = %e, "backup mislukt"), // staat ook als 'backup.failed' in het auditlog
    }
}

async fn retention(s: AppState) {
    let days: i64 = db::settings::get(&s.pool, "retention.days").await.ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
    match db::maintenance::purge_expired(&s.pool, days).await {
        // Eerst de DB (al gecommit), dan de bestanden (SPEC §9.1).
        Ok(files) => {
            let removed = remove_files(&s.cfg.paths.data_dir, &files);
            if !files.is_empty() {
                tracing::info!(removed, "bewaartermijn: bestanden verwijderd");
            }
        }
        Err(e) => {
            tracing::error!(error = %e, "bewaartermijn mislukt");
            let _ = db::audit::record(&s.pool, &db::Actor::system(), "retention.failed", "retention", None, serde_json::json!({ "error": e.to_string() })).await;
        }
    }
}

/// Wist relatieve paden onder `data_dir`; pad met `..` of absoluut wordt genegeerd. Geeft het aantal verwijderde bestanden.
pub fn remove_files(data_dir: &Path, rel: &[String]) -> usize {
    rel.iter()
        .filter(|r| Path::new(r).components().all(|c| matches!(c, Component::Normal(_))))
        .filter(|r| std::fs::remove_file(data_dir.join(r)).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_files_stays_inside_data_dir() {
        let base = std::env::temp_dir().join(format!("crovus-rm-{}", db::new_reference('T')));
        std::fs::create_dir_all(base.join("documents")).unwrap();
        std::fs::write(base.join("documents/a.pdf"), b"x").unwrap();
        let outside = base.parent().unwrap().join(format!("crovus-outside-{}", db::new_reference('T')));
        std::fs::write(&outside, b"x").unwrap();
        let rel_out = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        assert_eq!(remove_files(&base, &["documents/a.pdf".into(), rel_out, "/etc/passwd".into(), "bestaat-niet".into()]), 1);
        assert!(outside.exists());
        let _ = (std::fs::remove_file(outside), std::fs::remove_dir_all(base));
    }
}
