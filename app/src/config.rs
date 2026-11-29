//! Eigenaar: BE1. Bootstrap-config (TOML), alleen machine-/installatiezaken. Functionele instellingen staan
//! in de settings-tabel (SPEC §10.2). Voorbeeld: config.example.toml.
use serde::Deserialize;
use std::path::{Path, PathBuf};

// ponytail: geen Debug-derive; bevat nu geen secrets, maar zo blijft dat ook bij uitbreiding veilig.
#[derive(Deserialize, Clone, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub paths: Paths,
    pub log: Log,
    pub backup: Backup,
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    /// Luisteradres HTTPS (of HTTP als er geen certificaat is).
    pub listen: String,
    /// PEM-certificaat en -sleutel; leeg = alleen HTTP (waarschuwing in log en banner voor beheerders).
    pub tls_cert: String,
    pub tls_key: String,
    /// Zonder tls_cert/tls_key: zelfgetekend certificaat in <data_dir>/tls maken (browser waarschuwt). false = alleen HTTP.
    pub tls_self_signed: bool,
    /// Extra HTTP-poort die doorstuurt naar HTTPS; 0 = uit.
    pub http_redirect_port: u16,
    pub session_hours: i64,
    /// Max. uploadgrootte in MB (briefpapier, scan, import).
    pub max_upload_mb: usize,
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Paths {
    /// Database, documents/, letterhead/, tmp/, logs/, secret.key.
    pub data_dir: PathBuf,
    /// Leeg = naast de binary (third-party/qpdf/bin), dan PATH.
    pub qpdf: String,
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    /// tracing-filter, bv. "info" of "info,app=debug".
    pub level: String,
    /// Aantal dagbestanden in <data_dir>/logs.
    pub keep_days: usize,
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Backup {
    /// Netwerkshare of map; leeg = geen backup (waarschuwing op dashboard voor beheerders).
    pub target_dir: String,
    /// Lokale tijd "HH:MM".
    pub time: String,
    /// Aantal DB-backups dat bewaard blijft.
    pub keep: usize,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8443".into(),
            tls_cert: String::new(),
            tls_key: String::new(),
            tls_self_signed: true,
            http_redirect_port: 0,
            session_hours: 12,
            max_upload_mb: 25,
        }
    }
}
impl Default for Paths {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            qpdf: String::new(),
        }
    }
}
impl Default for Log {
    fn default() -> Self {
        Self {
            level: "info".into(),
            keep_days: 30,
        }
    }
}
impl Default for Backup {
    fn default() -> Self {
        Self {
            target_dir: String::new(),
            time: "02:30".into(),
            keep: 14,
        }
    }
}

impl Config {
    /// HTTPS actief (eigen certificaat of zelfgetekend)? Bepaalt ook het `Secure`-attribuut van de sessiecookie.
    pub fn https_enabled(&self) -> bool {
        !self.server.tls_cert.is_empty() || self.server.tls_self_signed
    }

    /// qpdf: config → `third-party/qpdf/bin/qpdf(.exe)` naast de binary → `qpdf` uit PATH.
    pub fn qpdf_path(&self) -> PathBuf {
        if !self.paths.qpdf.is_empty() {
            return PathBuf::from(&self.paths.qpdf);
        }
        let exe = if cfg!(windows) { "qpdf.exe" } else { "qpdf" };
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("third-party").join("qpdf").join("bin").join(exe)))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from(exe))
    }
}

pub fn default_data_dir() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\ProgramData\Crovus")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/Crovus")
    } else {
        PathBuf::from("/var/lib/crovus")
    }
}

pub fn default_config_path() -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        default_data_dir().join("config.toml")
    } else {
        PathBuf::from("/etc/crovus/config.toml")
    }
}

/// Ontbrekend bestand = alle standaardwaarden.
pub fn load(path: &Path) -> anyhow::Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(toml::from_str(&s)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.into()),
    }
}
