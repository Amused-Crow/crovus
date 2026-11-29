//! Eigenaar: BE1. HTTPS met axum-server/rustls.
// bron: Web2Print RS src/https.rs (aangepast): daar uploadt beheer het certificaat via de UI; hier staat het pad in
// config.toml (`tls_cert`/`tls_key`) en is er een zelfgetekend certificaat als terugval. De redirect-hulpfuncties
// (`host_without_port`, `https_location`) zijn overgenomen.
use crate::web::{self, AppState};
use anyhow::{Context, Result};
use axum::{
    Router,
    extract::Request,
    http::header,
    response::{IntoResponse, Redirect, Response},
};
use axum_server::{Handle, tls_rustls::RustlsConfig};
use std::{net::SocketAddr, path::{Path, PathBuf}, time::Duration};

/// Start de server tot `shutdown` klaar is. HTTPS met eigen certificaat, anders zelfgetekend, anders HTTP (config).
pub async fn serve(state: AppState, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> Result<()> {
    let cfg = state.cfg.clone();
    let addr: SocketAddr = cfg.server.listen.parse().with_context(|| format!("server.listen '{}' is geen adres:poort", cfg.server.listen))?;
    let app = web::router(state);

    if !cfg.https_enabled() {
        let listener = tokio::net::TcpListener::from_std(bind(addr)?)?;
        tracing::warn!(%addr, "HTTP zonder TLS: stel tls_cert/tls_key in of zet tls_self_signed aan");
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(shutdown).await?;
        return Ok(());
    }

    let (cert, key) = if cfg.server.tls_cert.is_empty() {
        ensure_self_signed(&cfg.paths.data_dir.join("tls"))?
    } else {
        (PathBuf::from(&cfg.server.tls_cert), PathBuf::from(&cfg.server.tls_key))
    };
    let tls = RustlsConfig::from_pem_file(&cert, &key)
        .await
        .with_context(|| format!("certificaat {} / sleutel {} laden", cert.display(), key.display()))?;
    let handle = Handle::new();
    {
        let h = handle.clone();
        tokio::spawn(async move {
            shutdown.await;
            h.graceful_shutdown(Some(Duration::from_secs(10)));
        });
    }
    if cfg.server.http_redirect_port > 0 {
        let redirect_addr = SocketAddr::new(addr.ip(), cfg.server.http_redirect_port);
        let https_port = addr.port();
        let h = handle.clone();
        match tokio::net::TcpListener::bind(redirect_addr).await {
            Ok(l) => {
                let app = Router::new().fallback(move |req: Request| async move { redirect_to_https(req, https_port) });
                tokio::spawn(async move {
                    let _ = axum::serve(l, app).with_graceful_shutdown(async move { h.listening().await; std::future::pending::<()>().await }).await;
                });
            }
            // Een bezette poort 80 mag HTTPS niet tegenhouden.
            Err(e) => tracing::error!(error = %e, %redirect_addr, "doorstuur-poort niet beschikbaar"),
        }
    }
    // Eerst binden, dan pas "actief" melden: een bezette poort geeft zo een duidelijke fout in plaats van een kale os error 98.
    let listener = bind(addr)?;
    tracing::info!(%addr, cert = %cert.display(), "HTTPS actief");
    axum_server::from_tcp_rustls(listener, tls)?.handle(handle).serve(app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

/// Opent de luisterpoort (nonblocking) met een foutmelding die zegt wat er mis is en wat te doen.
fn bind(addr: SocketAddr) -> Result<std::net::TcpListener> {
    let l = std::net::TcpListener::bind(addr).with_context(|| {
        format!("poort {addr} openen (al in gebruik door een ander programma?); kies een vrije poort met server.listen in config.toml")
    })?;
    l.set_nonblocking(true)?;
    Ok(l)
}

fn redirect_to_https(req: Request, https_port: u16) -> Response {
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).map(host_without_port).unwrap_or_default();
    if host.is_empty() {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    let path = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
    Redirect::temporary(&https_location(&host, https_port, path)).into_response()
}

fn host_without_port(host: &str) -> String {
    if let Some(end) = host.strip_prefix('[').and_then(|rest| rest.find(']')) {
        return host[..end + 2].to_string();
    }
    host.split(':').next().unwrap_or_default().to_string()
}

fn https_location(host: &str, port: u16, path: &str) -> String {
    if port == 443 { format!("https://{host}{path}") } else { format!("https://{host}:{port}{path}") }
}

/// Zelfgetekend certificaat in `dir` (cert.pem, key.pem); bestaand paar blijft staan.
/// Browsers waarschuwen één keer; een eigen certificaat (config) is beter. SAN's: localhost, 127.0.0.1 en de computernaam.
pub fn ensure_self_signed(dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    if cert.is_file() && key.is_file() {
        return Ok((cert, key));
    }
    std::fs::create_dir_all(dir)?;
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .unwrap_or_default();
    let host = host.trim();
    if !host.is_empty() && !names.iter().any(|n| n == host) {
        names.push(host.to_string());
    }
    let ck = rcgen::generate_simple_self_signed(names).context("zelfgetekend certificaat maken")?;
    write_private(&key, ck.signing_key.serialize_pem().as_bytes())?;
    std::fs::write(&cert, ck.cert.pem())?;
    tracing::warn!(cert = %cert.display(), "zelfgetekend certificaat gemaakt; vervang door een eigen certificaat via tls_cert/tls_key");
    Ok((cert, key))
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    std::io::Write::write_all(&mut o.open(path)?, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_keeps_host_path_and_https_port() {
        assert_eq!(host_without_port("print.example.nl:7310"), "print.example.nl");
        assert_eq!(host_without_port("[::1]:7310"), "[::1]");
        assert_eq!(host_without_port("10.0.0.5"), "10.0.0.5");
        assert_eq!(https_location("crovus.example.nl", 8443, "/assets?q=1"), "https://crovus.example.nl:8443/assets?q=1");
        assert_eq!(https_location("crovus.example.nl", 443, "/"), "https://crovus.example.nl/");
    }

    /// Een bezette poort geeft een fout die het adres en de config-sleutel noemt.
    #[test]
    fn bind_in_use_names_address_and_setting() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let err = format!("{:#}", bind(taken.local_addr().unwrap()).unwrap_err());
        assert!(err.contains(&taken.local_addr().unwrap().to_string()) && err.contains("server.listen"), "{err}");
    }

    /// Het zelfgetekende paar is bruikbaar voor rustls en wordt bij de tweede start hergebruikt.
    #[tokio::test]
    async fn self_signed_loads_and_is_reused() {
        let dir = std::env::temp_dir().join(format!("crovus-tls-{}", db::new_reference('T')));
        let (c, k) = ensure_self_signed(&dir).unwrap();
        let before = std::fs::read(&c).unwrap();
        RustlsConfig::from_pem_file(&c, &k).await.expect("rustls accepteert het paar");
        ensure_self_signed(&dir).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), before);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&k).unwrap().permissions()) & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }
}
