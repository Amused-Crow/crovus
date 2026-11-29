//! Eigenaar: BE1. Windows-service (alleen Windows); Debian (systemd) en macOS (launchd) hebben geen code nodig: zie packaging/.
// bron: Web2Print RS src/windows_service_host.rs (aangepast): servicenaam "Crovus", stop/shutdown sluit `crate::run` netjes af.
use anyhow::{Context, Result};
use std::{ffi::OsString, sync::{OnceLock, mpsc}, time::Duration};
use windows_service::{
    define_windows_service,
    service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType},
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

const SERVICE_NAME: &str = "Crovus";

/// De SCM-callback heeft geen parameters; het configpad gaat via deze cel.
static CONFIG: OnceLock<std::path::PathBuf> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// Wordt aangeroepen door `crovus service --config <pad>` (zo registreert de installer de service).
pub fn run_dispatcher(config_path: std::path::PathBuf) -> Result<()> {
    let _ = CONFIG.set(config_path);
    service_dispatcher::start(SERVICE_NAME, ffi_service_main).context("Windows Service Control Manager kon Crovus niet starten")
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(error) = run_service() {
        tracing::error!(error = %format!("{error:#}"), "Crovus-service is afgebroken");
    }
}

fn status(state: ServiceState, controls: ServiceControlAccept, wait_hint: Duration) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: controls,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint,
        process_id: None,
    }
}

fn run_service() -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::sync_channel::<()>(1);
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            let _ = stop_tx.try_send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let handle = service_control_handler::register(SERVICE_NAME, handler).context("SCM-control-handler registreren")?;
    handle.set_service_status(status(ServiceState::StartPending, ServiceControlAccept::empty(), Duration::from_secs(30)))?;

    let config_path = CONFIG.get().cloned().unwrap_or_else(crate::config::default_config_path);
    let cfg = crate::config::load(&config_path)?;
    let _log = crate::logging::init(&cfg, false);
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().context("tokio-runtime starten")?;
    handle.set_service_status(status(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN | ServiceControlAccept::PRESHUTDOWN,
        Duration::ZERO,
    ))?;
    let result = runtime.block_on(crate::run(cfg, async move {
        let _ = tokio::task::spawn_blocking(move || stop_rx.recv()).await;
    }));

    handle.set_service_status(status(ServiceState::StopPending, ServiceControlAccept::empty(), Duration::from_secs(30)))?;
    // Bij een fout stopt de service met een foutcode: Windows logt dat en herstart volgens de herstelinstellingen.
    let mut stopped = status(ServiceState::Stopped, ServiceControlAccept::empty(), Duration::ZERO);
    if let Err(error) = result {
        tracing::error!(error = %format!("{error:#}"), "Crovus-server stopte met een fout");
        stopped.exit_code = ServiceExitCode::ServiceSpecific(1);
    }
    handle.set_service_status(stopped)?;
    Ok(())
}
