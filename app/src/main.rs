//! Eigenaar: BE1. Commando's:
//!   crovus [run] [--demo] [--config PAD]  server in de voorgrond (ook zo onder systemd/launchd)
//!   crovus service [--config PAD]        Windows-service (door de installer geregistreerd)
//!   crovus create-admin GEBRUIKER [--config PAD]   lokaal noodaccount (admin) maken/resetten; wachtwoord via stdin
//!   crovus backup-now [--config PAD]     eenmalige backup (test en voor updates)
use anyhow::{Context, Result, bail};
use std::{io::BufRead, path::PathBuf};

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let config_path = match args.iter().position(|a| a == "--config") {
        Some(i) if i + 1 < args.len() => {
            let p = PathBuf::from(args.remove(i + 1));
            args.remove(i);
            p
        }
        Some(_) => bail!("--config vraagt een pad"),
        None => app::config::default_config_path(),
    };
    let demo = match args.iter().position(|a| a == "--demo") {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    let cmd = args.first().cloned();
    // De service leest zijn config zelf (de SCM start hem zonder console).
    #[cfg(windows)]
    if cmd.as_deref() == Some("service") {
        return app::service::run_dispatcher(config_path);
    }
    let cfg = app::config::load(&config_path).with_context(|| format!("config {} laden", config_path.display()))?;
    let _log = app::logging::init(&cfg, true);
    let rt = tokio::runtime::Runtime::new()?;

    match cmd.as_deref() {
        None | Some("run") => rt.block_on(app::run_with(cfg, demo, async {
            wait_for_signal().await;
        })),
        Some("create-admin") => {
            let user = args.get(1).context("gebruik: crovus create-admin GEBRUIKER (wachtwoord via stdin)")?;
            let mut password = String::new();
            std::io::stdin().lock().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            rt.block_on(app::create_admin(&cfg, user, password))?;
            println!("Beheerder '{user}' is klaar.");
            Ok(())
        }
        Some("backup-now") => {
            if cfg.backup.target_dir.is_empty() {
                bail!("backup.target_dir is niet ingesteld");
            }
            rt.block_on(async {
                let state = app::build_state(cfg).await?;
                let b = &state.cfg.backup;
                // Fout = exitcode ≠ 0, zodat een script vóór een upgrade stopt (inspectie GT-REV-103).
                let file = db::maintenance::backup(&state.pool, &state.cfg.paths.data_dir, std::path::Path::new(&b.target_dir), b.keep)
                    .await
                    .context("backup mislukt")?;
                println!("Backup klaar: {}", file.display());
                Ok(())
            })
        }
        Some(other) => bail!("onbekend commando: {other}"),
    }
}

/// Ctrl-C, en op Unix ook SIGTERM (systemd stop, launchd).
async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
