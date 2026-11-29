//! Server-side printen (SPEC §4.3): één functie `print_pdf`, per OS een eigen achterkant.
//! bron: Web2Print RS src/cups.rs (CUPS `lp`/`lpstat`), src/pdfium_print.rs en src/windows_print.rs (PDFium -> GDI/Winspool).
//! Testen en demo's printen nooit fysiek: zet `CROVUS_PRINT_CAPTURE=<map>`, dan wordt de PDF daarheen
//! gekopieerd (capture/dry-run) en wordt er niets naar een printer gestuurd.
use anyhow::{Context, Result, bail};
use std::path::Path;

#[cfg(windows)]
mod windows;

/// Omgevingsvariabele voor de capture-modus.
pub const CAPTURE_ENV: &str = "CROVUS_PRINT_CAPTURE";

/// Leeg `printer` = standaardprinter. Err als de printer de job weigert of niet bestaat.
pub fn print_pdf(pdf: &Path, printer: &str) -> Result<()> {
    let capture = std::env::var_os(CAPTURE_ENV).map(std::path::PathBuf::from);
    print_with(pdf, printer, capture.as_deref())
}

/// Testbare kern: `capture` = Some(map) kopieert in plaats van te printen.
pub(crate) fn print_with(pdf: &Path, printer: &str, capture: Option<&Path>) -> Result<()> {
    let printer = printer.trim();
    if printer.len() > 127 || printer.chars().any(char::is_control) {
        bail!("ongeldige printernaam");
    }
    if !pdf.is_file() {
        bail!("PDF niet gevonden: {}", pdf.display());
    }
    if let Some(dir) = capture {
        std::fs::create_dir_all(dir)?;
        let name = pdf
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let safe: String = printer
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        std::fs::copy(pdf, dir.join(format!("{safe}--{name}")))
            .context("capture: kopiëren mislukt")?;
        tracing::info!(printer, "print gecaptured (dry-run), niets verstuurd");
        return Ok(());
    }
    submit(pdf, printer)
}

#[cfg(windows)]
fn submit(pdf: &Path, printer: &str) -> Result<()> {
    windows::submit_pdf(pdf, printer).map(|_| ())
}

#[cfg(not(windows))]
fn submit(pdf: &Path, printer: &str) -> Result<()> {
    // bron: Web2Print RS cups.rs. `lp` met vaste Engelse uitvoer, de PDF gaat als bestand mee (CUPS filtert zelf).
    let mut cmd = std::process::Command::new("lp");
    cmd.env("LC_ALL", "C")
        .env("LANG", "C")
        .args(["-t", "Crovus"]);
    if !printer.is_empty() {
        cmd.args(["-d", printer]);
    }
    cmd.arg("--").arg(pdf);
    let out = crate::run_with_timeout(cmd, std::time::Duration::from_secs(60))
        .context("lp starten (zijn de CUPS-clienttools geïnstalleerd?)")?;
    if !out.status.success() {
        bail!(
            "CUPS weigerde de taak: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Namen van de lokale printers, voor het keuzeveld in de instellingen (lege lijst = niets gevonden).
pub fn list_printers() -> Result<Vec<String>> {
    #[cfg(windows)]
    return windows::list_printers();
    #[cfg(not(windows))]
    {
        // bron: Web2Print RS cups.rs `lpstat -e`
        let mut cmd = std::process::Command::new("lpstat");
        cmd.env("LC_ALL", "C").env("LANG", "C").arg("-e");
        let out = crate::run_with_timeout(cmd, std::time::Duration::from_secs(5))
            .context("lpstat starten")?;
        if !out.status.success() {
            bail!("lpstat -e mislukte");
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_copies_and_does_not_print() {
        let dir = std::env::temp_dir().join(format!("docs-capture-{}", std::process::id()));
        let pdf = dir.join("in.pdf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&pdf, b"%PDF-1.4 test").unwrap();
        print_with(&pdf, "My Printer", Some(&dir.join("out"))).unwrap();
        assert!(dir.join("out").join("My_Printer--in.pdf").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonexistent_printer_is_an_error() {
        let pdf = std::env::temp_dir().join(format!("docs-noprint-{}.pdf", std::process::id()));
        std::fs::write(&pdf, b"%PDF-1.4 test").unwrap();
        // Zonder capture: geen CUPS of een onbekende wachtrij -> Err; er wordt nooit iets afgedrukt.
        assert!(print_with(&pdf, "Bestaat-Niet-Crovus-Test", None).is_err());
        assert!(print_with(&pdf, "bad\nname", None).is_err());
        let _ = std::fs::remove_file(&pdf);
    }
}
