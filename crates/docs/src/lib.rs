//! Eigenaar: BE3. Overeenkomst-/innamebewijs-PDF (Typst) met briefpapier/vervolgpapier (qpdf underlay),
//! SHA-256, HTML-voorbeeld van de tekst, en server-side printen.
//! Basis: poc/pdf-letterhead en Web2Print RS (pdf_finalize.rs, cups.rs, pdfium_print.rs) met bronvermelding.
//! Alle functies zijn synchroon (CPU/proces); de app roept ze aan via `tokio::task::spawn_blocking`.
pub mod labels;
mod markdown;
mod print;

pub use print::{CAPTURE_ENV, list_printers, print_pdf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Eén regel in de itemtabel. Alle tekst al vertaald/opgemaakt door de app.
#[derive(Debug, Clone, Default)]
pub struct DocItem {
    pub type_name: String,
    pub brand_model: String,
    pub serial_number: String,
    pub asset_tag: String,
    /// Vertaalde conditie, bv. "Goed".
    pub condition: String,
    pub note: String,
    /// Eigen velden als één regel onder het item, bv. "Lengte: 4,5 m · Roeiers: 2". Leeg = geen regel.
    pub extra: String,
}

#[derive(Debug, Clone, Default)]
pub struct Letterheads {
    /// Briefpapier, onder pagina 1. None = geen underlay.
    pub first: Option<PathBuf>,
    /// Vervolgpapier, onder pagina 2..z. None = geen underlay.
    pub continuation: Option<PathBuf>,
}

pub struct DocInput<'a> {
    /// agreement_templates.body: Markdown-subset met {{placeholders}} (SPEC §8).
    pub template: &'a str,
    /// Placeholdernaam (zonder accolades) → waarde, al opgemaakt in de documenttaal.
    pub values: &'a BTreeMap<String, String>,
    /// Voor {{items_table}} en {{items_condition_table}}.
    pub items: &'a [DocItem],
    /// i18n-teksten `pdf.*` in de documenttaal (tabelkoppen e.d.), sleutels zie SPEC §7.
    pub texts: &'a BTreeMap<String, String>,
    /// PNG van het canvas; None = lege tekenruimte voor handtekening op papier.
    pub signature_png: Option<&'a [u8]>,
    pub letterheads: &'a Letterheads,
    /// Pad naar qpdf (meegeleverd door de installer).
    pub qpdf: &'a Path,
}

#[derive(Debug)]
pub struct Rendered {
    pub pdf: Vec<u8>,
    pub sha256: String,
}

/// Rendert de PDF. Fout als er na invullen nog `{{` in de tekst staat (onbekende placeholder).
/// Gebruikersdata gaat altijd als Typst-stringliteral de bron in (zie `markdown::q`), nooit als markup.
pub fn render(input: &DocInput) -> Result<Rendered> {
    let t0 = Instant::now();
    if let Some(png) = input.signature_png {
        check_signature(png)?;
    }
    // B-007: zonder bedrijfsnaam ontstaan kapotte zinnen ("door  (de werkgever)"): weigeren.
    if input.values.get("company_name").is_none_or(|v| v.trim().is_empty()) {
        bail!("error.company_name_missing");
    }
    let blocks = markdown::parse(input.template);
    let ctx = markdown::Ctx {
        values: input.values,
        items: input.items,
        texts: input.texts,
        signature: input.signature_png.is_some(),
    };
    let src = markdown::to_typst(&blocks, &ctx, input.letterheads.first.is_some())?;
    let files: Vec<(&'static str, &[u8])> = input
        .signature_png
        .map(|p| ("signature.png", p))
        .into_iter()
        .collect();
    let content = typst_pdf_from(src, &files)?;
    let t_typst = t0.elapsed();
    let pdf = apply_letterheads(&content, input.letterheads, input.qpdf)?;
    let sha256 = sha256_hex(&pdf);
    tracing::info!(
        typst_ms = t_typst.as_millis() as u64,
        total_ms = t0.elapsed().as_millis() as u64,
        bytes = pdf.len(),
        "pdf gerenderd"
    );
    Ok(Rendered { pdf, sha256 })
}

/// Zelfde tekst als HTML (escaped), voor de voorbeeldweergave vóór het tekenen. {{employee_signature}} wordt leeg.
pub fn preview_html(
    template: &str,
    values: &BTreeMap<String, String>,
    items: &[DocItem],
    texts: &BTreeMap<String, String>,
) -> Result<String> {
    let blocks = markdown::parse(template);
    markdown::to_html(
        &blocks,
        &markdown::Ctx {
            values,
            items,
            texts,
            signature: false,
        },
    )
}

/// Placeholders die in `template` voorkomen maar niet bekend zijn (voor validatie bij opslaan van een eigen tekst).
pub fn unknown_placeholders(template: &str) -> Vec<String> {
    markdown::unknown_placeholders(template)
}

/// Namen van alle bekende placeholders (voor de hulptekst in het bewerkformulier).
pub fn known_placeholders() -> Vec<&'static str> {
    markdown::VALUE_PLACEHOLDERS
        .iter()
        .chain(markdown::BLOCK_PLACEHOLDERS)
        .copied()
        .collect()
}

/// Controle bij upload van briefpapier: geldige PDF (qpdf --check) met precies 1 pagina, anders Err met i18n-sleutel.
pub fn check_letterhead(pdf: &Path, qpdf: &Path) -> Result<()> {
    let head = {
        let mut b = [0u8; 5];
        std::fs::File::open(pdf)
            .and_then(|mut f| f.read_exact(&mut b))
            .map(|_| b)
            .unwrap_or_default()
    };
    if &head != b"%PDF-" {
        bail!("error.letterhead_invalid");
    }
    let mut cmd = Command::new(qpdf);
    cmd.arg("--check").arg(pdf);
    // exit 0 = ok, 3 = ok met waarschuwingen; versleuteld/kapot geeft 2.
    if !qpdf_ok(cmd).map_err(|_| anyhow!("error.letterhead_invalid"))? {
        bail!("error.letterhead_invalid");
    }
    match page_count(qpdf, pdf) {
        Ok(1) => Ok(()),
        Ok(_) => bail!("error.letterhead_pages"),
        Err(_) => bail!("error.letterhead_invalid"),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Schrijft naar `<path>.tmp`, fsync, rename. Maakt ontbrekende mappen aan.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return res;
    }
    #[cfg(unix)]
    if let Some(dir) = parent {
        // Ook de mapinvoer naar schijf (stroomuitval, scenario C7).
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

// ---------- intern ----------

/// Valideert een handtekening-PNG: geldige PNG en niet (vrijwel) leeg (B-008). Fouten zijn i18n-sleutels.
/// Leeg = minder dan 0,2% (min. 50) pixels met inkt: transparant, of bij een PNG zonder alpha bijna wit.
pub fn check_signature(png: &[u8]) -> Result<()> {
    use png::{ColorType, Decoder, Limits};
    if png.len() < 8 || png[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        bail!("error.signature_invalid");
    }
    let bad = |_| anyhow!("error.signature_invalid");
    let mut dec = Decoder::new_with_limits(std::io::Cursor::new(png), Limits { bytes: 64 << 20 });
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(bad)?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        bail!("error.signature_invalid");
    }
    let mut buf = vec![0; r.output_buffer_size().ok_or_else(|| anyhow!("error.signature_invalid"))?];
    let f = r.next_frame(&mut buf).map_err(bad)?;
    let px = &buf[..f.buffer_size()];
    let ink = match f.color_type {
        ColorType::Rgba => px.as_chunks::<4>().0.iter().filter(|p| p[3] > 16).count(),
        ColorType::GrayscaleAlpha => px.as_chunks::<2>().0.iter().filter(|p| p[1] > 16).count(),
        ColorType::Rgb => px.as_chunks::<3>().0.iter().filter(|p| p.iter().any(|c| *c < 240)).count(),
        ColorType::Grayscale => px.iter().filter(|c| **c < 240).count(),
        ColorType::Indexed => bail!("error.signature_invalid"),
    };
    if ink < (w * h / 500).max(50) {
        bail!("error.signature_missing");
    }
    Ok(())
}

/// Noto Emoji (monochroom, SIL OFL 1.1; licentie in assets/NotoEmoji-OFL.txt) als terugvalfont voor emoji.
const NOTO_EMOJI: &[u8] = include_bytes!("../assets/NotoEmoji.ttf");

/// Typst -> PDF. Fonts: alleen de ingebouwde set (Libertinus e.d.), zonder systeemfonts: reproduceerbaar en snel;
/// Typst embedt de gebruikte glyphs als subset in de PDF. ponytail: klantfont later via `include_dirs`.
fn typst_pdf_from(src: String, files: &[(&'static str, &[u8])]) -> Result<Vec<u8>> {
    use typst_as_lib::{TypstEngine, typst_kit_options::TypstKitFontOptions};
    let engine = TypstEngine::builder()
        .main_file(src)
        .with_static_file_resolver(files.iter().copied())
        .fonts([NOTO_EMOJI]) // B-016: anders verdwijnen emoji stil (Libertinus heeft geen glyphs)
        .search_fonts_with(TypstKitFontOptions::new().include_system_fonts(false))
        .build();
    let doc = engine
        .compile()
        .output
        .map_err(|e| anyhow!("Typst-compilatie mislukt: {e:?}"))?;
    typst_pdf::pdf(&doc, &Default::default()).map_err(|e| anyhow!("Typst-PDF mislukt: {e:?}"))
}

/// Tijdelijke map die zichzelf opruimt (de overeenkomst bevat persoonsgegevens).
struct TempDir(PathBuf);
impl TempDir {
    fn new() -> std::io::Result<Self> {
        static N: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!(
            "crovus-docs-{}-{nanos}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// qpdf-underlay: briefpapier onder pagina 1, vervolgpapier onder pagina 2..z.
/// bron: poc/pdf-letterhead en Web2Print RS pdf_finalize.rs (`underlay_args`, vervolgpapier alleen bij >= 2 pagina's).
fn apply_letterheads(content: &[u8], lh: &Letterheads, qpdf: &Path) -> Result<Vec<u8>> {
    if lh.first.is_none() && lh.continuation.is_none() {
        return Ok(content.to_vec());
    }
    let tmp = TempDir::new().context("tijdelijke map maken")?;
    let mut current = tmp.0.join("content.pdf");
    std::fs::write(&current, content)?;
    let steps = [
        (lh.first.as_deref(), "1", "step1.pdf"),
        (lh.continuation.as_deref(), "2-z", "step2.pdf"),
    ];
    for (underlay, to, out_name) in steps {
        let Some(underlay) = underlay else { continue };
        if to == "2-z" && page_count(qpdf, &current)? < 2 {
            continue; // eenpagina's krijgen geen vervolgpapier
        }
        let out = tmp.0.join(out_name);
        let mut cmd = Command::new(qpdf);
        cmd.arg(&current)
            .arg("--underlay")
            .arg(underlay)
            .args([&format!("--to={to}"), "--from=1", "--repeat=1", "--"])
            .arg(&out);
        if !qpdf_ok(cmd)? || !out.is_file() {
            bail!("error.letterhead_invalid");
        }
        current = out;
    }
    std::fs::read(&current).context("PDF lezen")
}

/// Voert qpdf uit; exit 0 en 3 (geslaagd met waarschuwingen) = true.
fn qpdf_ok(cmd: Command) -> Result<bool> {
    let out = run_with_timeout(cmd, Duration::from_secs(30)).context("qpdf starten")?;
    match out.status.code() {
        Some(0) | Some(3) => Ok(true),
        _ => {
            tracing::warn!(stderr = %String::from_utf8_lossy(&out.stderr).trim(), "qpdf faalde");
            Ok(false)
        }
    }
}

/// Aantal pagina's via `qpdf --show-npages`.
pub fn page_count(qpdf: &Path, pdf: &Path) -> Result<u32> {
    let mut cmd = Command::new(qpdf);
    cmd.arg("--show-npages").arg(pdf);
    let out = run_with_timeout(cmd, Duration::from_secs(30)).context("qpdf starten")?;
    if !out.status.success() {
        bail!("qpdf kon het aantal pagina's niet bepalen");
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .context("ongeldige qpdf-paginatelling")
}

/// Start een proces en wacht hooguit `limit`; daarna wordt het gestopt (geen wezen). Stdout/stderr worden
/// in eigen threads gelezen zodat een volle pipe het proces niet laat vastlopen.
/// bron: Web2Print RS cups.rs `output_with_timeout`.
pub(crate) fn run_with_timeout(mut cmd: Command, limit: Duration) -> std::io::Result<Output> {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // geen consolevenster
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            b
        })
    };
    let so = read(Box::new(child.stdout.take().expect("piped")));
    let se = read(Box::new(child.stderr.take().expect("piped")));
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "proces time-out",
                ));
            }
        }
    };
    Ok(Output {
        status,
        stdout: so.join().unwrap_or_default(),
        stderr: se.join().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIG: &[u8] = include_bytes!("../testdata/signature.png");
    const ISSUE_EN: &str = include_str!("../../../content/agreements/issue_agreement.en.md");
    const ISSUE_DE: &str = include_str!("../../../content/agreements/issue_agreement.de.md");
    const RETURN_NL: &str = include_str!("../../../content/agreements/return_receipt.nl.md");

    fn qpdf() -> PathBuf {
        PathBuf::from("qpdf")
    }
    fn have(tool: &str) -> bool {
        Command::new(tool).arg("--version").output().is_ok()
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("docs-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn texts() -> BTreeMap<String, String> {
        [
            ("pdf.col_type", "Type"),
            ("pdf.col_brand_model", "Brand / model"),
            ("pdf.col_serial", "Serial number"),
            ("pdf.col_tag", "Asset tag"),
            ("pdf.col_condition", "Condition"),
            ("pdf.col_note", "Note"),
            ("pdf.retention_days", "for 365 days"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }
    fn values(name: &str) -> BTreeMap<String, String> {
        [
            ("employee_name", name),
            ("employee_id", "E-1001"),
            ("department", "Kitchen"),
            ("company_name", "Hotel Test BV"),
            ("location", "Rotterdam"),
            ("issue_date", "22 Nov 2026"),
            ("return_date", "22 Nov 2026"),
            ("issuer_name", "Ina Issuer"),
            ("reference", "I-7F3A9C21"),
            ("retention_period", "for 365 days"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }
    fn items(n: usize) -> Vec<DocItem> {
        (0..n)
            .map(|i| DocItem {
                type_name: ["Laptop", "Phone", "Headset", "Mouse"][i % 4].into(),
                brand_model: format!("Brand {i} Model X-{i}"),
                serial_number: format!("SN-{i:04}-ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
                asset_tag: format!("T{i:05}"),
                condition: "Good".into(),
                note: if i % 3 == 0 {
                    "Scratch on the lid, some more words to wrap the note".into()
                } else {
                    String::new()
                },
                extra: if i % 2 == 0 { "Lengte: 4,5 m · Roeiers: 2".into() } else { String::new() },
            })
            .collect()
    }

    /// Typst-gegenereerd briefpapier: blauwe balk (eerste) of groene balk (vervolg), 1 pagina.
    fn make_letterhead(path: &Path, color: &str) {
        let src = format!(
            "#set page(paper: \"a4\", margin: 0pt)\n#place(top, rect(width: 100%, height: 30mm, fill: rgb(\"{color}\")))\n"
        );
        std::fs::write(path, typst_pdf_from(src, &[]).unwrap()).unwrap();
    }

    /// Kleur van een pixel (mm vanaf linksboven) op pagina `page` via pdftoppm.
    fn pixel(pdf: &Path, page: u32, x_mm: f32, y_mm: f32) -> [u8; 3] {
        let out = Command::new("pdftoppm")
            .args([
                "-r",
                "50",
                "-f",
                &page.to_string(),
                "-l",
                &page.to_string(),
                "-singlefile",
            ])
            .arg(pdf)
            .output()
            .unwrap();
        let d = out.stdout;
        // P6\nW H\n255\n
        let mut parts = d.splitn(4, |b| *b == b'\n');
        parts.next();
        let dim = String::from_utf8_lossy(parts.next().unwrap()).to_string();
        parts.next();
        let data = parts.next().unwrap();
        let w: usize = dim.split(' ').next().unwrap().parse().unwrap();
        let (x, y) = ((x_mm / 25.4 * 50.0) as usize, (y_mm / 25.4 * 50.0) as usize);
        let o = (y * w + x) * 3;
        [data[o], data[o + 1], data[o + 2]]
    }

    fn render_with(
        template: &str,
        name: &str,
        n_items: usize,
        sig: bool,
        lh: &Letterheads,
    ) -> Result<Rendered> {
        let (v, t, it) = (values(name), texts(), items(n_items));
        render(&DocInput {
            template,
            values: &v,
            items: &it,
            texts: &t,
            signature_png: sig.then_some(SIG),
            letterheads: lh,
            qpdf: &qpdf(),
        })
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn write_atomic_creates_dirs_and_replaces() {
        let d = tmp("atomic");
        let p = d.join("a/b/c.pdf");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert!(!d.join("a/b/c.pdf.tmp").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn one_page_plain_and_three_languages() {
        for (tpl, name) in [
            (ISSUE_EN, "Jan de Vries"),
            (ISSUE_DE, "Jürgen Müller-Weiß"),
            (RETURN_NL, "Zoë Ångström"),
        ] {
            let r = render_with(tpl, name, 3, true, &Letterheads::default()).unwrap();
            assert!(r.pdf.starts_with(b"%PDF-"));
            assert_eq!(r.sha256, sha256_hex(&r.pdf));
        }
    }

    #[test]
    fn letterhead_on_page_one_and_continuation_on_two_plus() {
        if !have("pdftoppm") {
            eprintln!("pdftoppm ontbreekt: test overgeslagen");
            return;
        }
        let d = tmp("lh");
        let (first, cont) = (d.join("first.pdf"), d.join("cont.pdf"));
        make_letterhead(&first, "#1f6feb");
        make_letterhead(&cont, "#2da44e");
        check_letterhead(&first, &qpdf()).unwrap();
        let lh = Letterheads {
            first: Some(first),
            continuation: Some(cont),
        };
        let r = render_with(ISSUE_EN, "Jan de Vries", 30, true, &lh).unwrap(); // 30 items = meerdere pagina's
        let out = d.join("out.pdf");
        std::fs::write(&out, &r.pdf).unwrap();
        let n = page_count(&qpdf(), &out).unwrap();
        assert!(n >= 3, "verwacht >= 3 pagina's, kreeg {n}");
        let blue = pixel(&out, 1, 100.0, 10.0);
        assert!(
            blue[2] > 200 && blue[0] < 80,
            "pagina 1 hoort blauw: {blue:?}"
        );
        for p in 2..=n {
            let green = pixel(&out, p, 100.0, 10.0);
            assert!(
                green[1] > 130 && green[0] < 80 && green[2] < 120,
                "pagina {p} hoort groen: {green:?}"
            );
        }
        // Eén pagina: alleen briefpapier, geen vervolgpapier.
        let r1 = render_with(
            "# Short\n\n{{items_table}}\n\n{{employee_signature}}\n",
            "Jan",
            1,
            false,
            &lh,
        )
        .unwrap();
        let o1 = d.join("one.pdf");
        std::fs::write(&o1, &r1.pdf).unwrap();
        assert_eq!(page_count(&qpdf(), &o1).unwrap(), 1);
        assert!(pixel(&o1, 1, 100.0, 10.0)[2] > 200);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn default_amusedcrow_letterhead_works_if_present() {
        let dir = Path::new("dev-assets");
        let (f, c) = (
            dir.join("amusedcrow-briefpapier-eerste-pagina.pdf"),
            dir.join("amusedcrow-vervolgpapier.pdf"),
        );
        if !f.is_file() || !c.is_file() {
            return;
        }
        check_letterhead(&f, &qpdf()).unwrap();
        let lh = Letterheads {
            first: Some(f),
            continuation: Some(c),
        };
        let r = render_with(ISSUE_EN, "Jan de Vries", 20, true, &lh).unwrap();
        let o = tmp("ac").join("o.pdf");
        std::fs::write(&o, r.pdf).unwrap();
        assert!(page_count(&qpdf(), &o).unwrap() >= 2);
        let _ = std::fs::remove_dir_all(o.parent().unwrap());
    }

    #[test]
    fn hostile_names_are_data_not_markup() {
        let nasty = "Mr \"Quote\" \\back #show: x => [] *star* _u_ {{company_name}} `c` $m$ ä ö ü ß <b>x</b>";
        let r = render_with(
            "# Title\n\nName: {{employee_name}}\n\n{{items_table}}\n",
            nasty,
            2,
            false,
            &Letterheads::default(),
        )
        .unwrap();
        if have("pdftotext") {
            let d = tmp("nasty");
            let p = d.join("n.pdf");
            std::fs::write(&p, &r.pdf).unwrap();
            let txt = String::from_utf8(
                Command::new("pdftotext")
                    .arg(&p)
                    .arg("-")
                    .output()
                    .unwrap()
                    .stdout,
            )
            .unwrap();
            let flat: String = txt.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                flat.contains("{{company_name}}")
                    && flat.contains("#show: x => []")
                    && flat.contains("*star*")
                    && flat.contains("ä ö ü ß"),
                "{flat}"
            );
            let _ = std::fs::remove_dir_all(d);
        }
        // Gebruikersdata in itemtabel en notities ook.
        let mut it = items(1);
        it[0].note = "\"; #panic() \\ {{x}}".into();
        let (v, t) = (values("A"), texts());
        render(&DocInput {
            template: "{{items_condition_table}}",
            values: &v,
            items: &it,
            texts: &t,
            signature_png: None,
            letterheads: &Letterheads::default(),
            qpdf: &qpdf(),
        })
        .unwrap();
    }

    #[test]
    fn unknown_placeholder_fails_render_and_is_listed() {
        assert!(render_with("Hello {{nope}}", "A", 1, false, &Letterheads::default()).is_err());
        assert_eq!(unknown_placeholders(ISSUE_EN), Vec::<String>::new());
        assert_eq!(unknown_placeholders("{{x}} {{employee_name}}"), vec!["x"]);
    }

    #[test]
    fn signature_must_be_png() {
        let (v, t) = (values("A"), texts());
        let r = render(&DocInput {
            template: "{{employee_signature}}",
            values: &v,
            items: &[],
            texts: &t,
            signature_png: Some(b"not a png"),
            letterheads: &Letterheads::default(),
            qpdf: &qpdf(),
        });
        assert!(r.is_err());
    }

    #[test]
    fn check_letterhead_rules() {
        let d = tmp("chk");
        let ok = d.join("ok.pdf");
        make_letterhead(&ok, "#123456");
        check_letterhead(&ok, &qpdf()).unwrap();
        // 2 pagina's
        let two = d.join("two.pdf");
        std::fs::write(
            &two,
            typst_pdf_from("#set page(paper: \"a4\")\nA\n#pagebreak()\nB".into(), &[]).unwrap(),
        )
        .unwrap();
        assert_eq!(
            check_letterhead(&two, &qpdf()).unwrap_err().to_string(),
            "error.letterhead_pages"
        );
        // geen PDF
        let bad = d.join("bad.pdf");
        std::fs::write(&bad, b"hello").unwrap();
        assert_eq!(
            check_letterhead(&bad, &qpdf()).unwrap_err().to_string(),
            "error.letterhead_invalid"
        );
        // PDF-kop maar kapot
        std::fs::write(&bad, b"%PDF-1.7\ngarbage").unwrap();
        assert_eq!(
            check_letterhead(&bad, &qpdf()).unwrap_err().to_string(),
            "error.letterhead_invalid"
        );
        // beschermd (gebruikerswachtwoord)
        let enc = d.join("enc.pdf");
        let st = Command::new("qpdf")
            .args(["--encrypt", "u", "o", "256", "--"])
            .arg(&ok)
            .arg(&enc)
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(
            check_letterhead(&enc, &qpdf()).unwrap_err().to_string(),
            "error.letterhead_invalid"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn preview_html_is_escaped_and_fills_tables() {
        let (v, t, it) = (values("<script>alert(1)</script>"), texts(), items(2));
        let h = preview_html(ISSUE_EN, &v, &it, &t).unwrap();
        assert!(!h.contains("<script>") && h.contains("&lt;script&gt;"));
        assert!(h.contains("<table class=\"items\">") && h.contains("SN-0001"));
        assert!(!h.contains("{{"));
    }

    /// Meting: uitgifte van 3 items inclusief PDF (SPEC §9.7, doel < 45 s totaal; PDF zelf ruim eronder).
    #[test]
    fn timing_three_items_with_letterhead() {
        let d = tmp("time");
        let (first, cont) = (d.join("f.pdf"), d.join("c.pdf"));
        make_letterhead(&first, "#1f6feb");
        make_letterhead(&cont, "#2da44e");
        let lh = Letterheads {
            first: Some(first),
            continuation: Some(cont),
        };
        let _warm = render_with(ISSUE_EN, "Warm", 3, true, &lh).unwrap();
        let t = Instant::now();
        let r = render_with(ISSUE_EN, "Jan de Vries", 3, true, &lh).unwrap();
        let ms = t.elapsed().as_millis();
        eprintln!(
            "PDF 3 items + handtekening + briefpapier: {ms} ms, {} bytes",
            r.pdf.len()
        );
        assert!(ms < 10_000, "te traag: {ms} ms");
        if let Some(dump) = std::env::var_os("DOCS_DUMP_DIR") {
            let _ = std::fs::create_dir_all(&dump);
            std::fs::write(Path::new(&dump).join("issue3.pdf"), &r.pdf).unwrap();
            let ac = Path::new("dev-assets");
            let lh = Letterheads {
                first: Some(ac.join("amusedcrow-briefpapier-eerste-pagina.pdf")),
                continuation: Some(ac.join("amusedcrow-vervolgpapier.pdf")),
            };
            let r = render_with(ISSUE_DE, "Jürgen Müller-Weiß", 14, true, &lh).unwrap();
            std::fs::write(Path::new(&dump).join("issue14-ac.pdf"), &r.pdf).unwrap();
            let r = render_with(RETURN_NL, "Zoë Ångström", 3, false, &lh).unwrap();
            std::fs::write(Path::new(&dump).join("return-nl-ac.pdf"), &r.pdf).unwrap();
        }
        let _ = std::fs::remove_dir_all(d);
    }

    fn pdf_text(pdf: &[u8], page: Option<u32>, name: &str) -> String {
        let d = tmp(name);
        let p = d.join("t.pdf");
        std::fs::write(&p, pdf).unwrap();
        let mut c = Command::new("pdftotext");
        if let Some(n) = page {
            c.args(["-f", &n.to_string(), "-l", &n.to_string()]);
        }
        let t = String::from_utf8(c.arg(&p).arg("-").output().unwrap().stdout).unwrap();
        let _ = std::fs::remove_dir_all(d);
        t
    }

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend(f(x, y));
            }
        }
        e.write_header().unwrap().write_image_data(&data).unwrap();
        out
    }

    #[test]
    fn signature_section_never_splits_over_pages() {
        // B-004: voor elk aantal items staat "Signature:" t/m de laatste "Date:" op dezelfde pagina.
        if !have("pdftotext") || !have("pdftoppm") {
            return;
        }
        let d = tmp("sigsplit");
        let (first, cont) = (d.join("a.pdf"), d.join("b.pdf"));
        make_letterhead(&first, "#0969da");
        make_letterhead(&cont, "#2da44e");
        let lh = Letterheads { first: Some(first), continuation: Some(cont) };
        for n in 0..=24 {
            let r = render_with(ISSUE_EN, "Jan de Vries", n, true, &lh).unwrap();
            let p = d.join("o.pdf");
            std::fs::write(&p, &r.pdf).unwrap();
            let pages = page_count(&qpdf(), &p).unwrap();
            let last = pdf_text(&r.pdf, Some(pages), "sigsplit-last");
            assert!(
                last.contains("Signature:") && last.contains("Issued by"),
                "n={n}: handtekeningblok verspreid over pagina's:\n{last}"
            );
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn custom_fields_appear_under_the_item() {
        // B-005
        if !have("pdftotext") {
            return;
        }
        let r = render_with(ISSUE_EN, "Jan", 2, false, &Letterheads::default()).unwrap();
        let t = pdf_text(&r.pdf, None, "extra");
        assert!(t.contains("Lengte: 4,5 m") && t.contains("Roeiers: 2"), "{t}");
        assert_eq!(t.matches("Lengte: 4,5 m").count(), 1, "alleen het item met velden");
        let (v, tx, mut it) = (values("A"), texts(), items(1));
        it[0].extra.clear();
        let html = preview_html(ISSUE_EN, &v, &it, &tx).unwrap();
        assert!(!html.contains("item-extra"));
        it[0].extra = "A: <b>x</b>".into();
        let html = preview_html(ISSUE_EN, &v, &it, &tx).unwrap();
        assert!(html.contains("item-extra") && html.contains("A: &lt;b&gt;x&lt;/b&gt;"));
    }

    #[test]
    fn empty_company_name_is_refused() {
        // B-007
        let mut v = values("Jan");
        let (t, it) = (texts(), items(1));
        for name in ["", "  "] {
            v.insert("company_name".into(), name.into());
            let e = render(&DocInput {
                template: ISSUE_EN,
                values: &v,
                items: &it,
                texts: &t,
                signature_png: None,
                letterheads: &Letterheads::default(),
                qpdf: &qpdf(),
            })
            .unwrap_err();
            assert_eq!(e.to_string(), "error.company_name_missing");
        }
    }

    #[test]
    fn empty_signature_is_refused() {
        // B-008
        assert!(check_signature(SIG).is_ok());
        let clear = png(400, 150, |_, _| [0, 0, 0, 0]);
        assert_eq!(check_signature(&clear).unwrap_err().to_string(), "error.signature_missing");
        // alleen onzichtbare ruis (alpha 1) en een stipje van 3x3
        let faint = png(400, 150, |x, y| [0, 0, 0, ((x + y) % 2) as u8]);
        assert!(check_signature(&faint).is_err());
        let dot = png(400, 150, |x, y| if x < 3 && y < 3 { [0, 0, 0, 255] } else { [0, 0, 0, 0] });
        assert!(check_signature(&dot).is_err());
        // een streep van 200x3 px is wel een handtekening
        let line = png(400, 150, |x, y| if x < 200 && (70..73).contains(&y) { [0, 0, 0, 255] } else { [0; 4] });
        assert!(check_signature(&line).is_ok());
        assert_eq!(check_signature(b"\x89PNG\r\n\x1a\nrommel").unwrap_err().to_string(), "error.signature_invalid");
        // witte PNG zonder alpha is ook leeg
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, 100, 50);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&vec![255u8; 100 * 50 * 3]).unwrap();
        assert!(check_signature(&out).is_err());
    }

    #[test]
    fn emoji_are_rendered_not_dropped() {
        // B-016
        if !have("pdffonts") {
            return;
        }
        let r = render_with("Naam: {{employee_name}}\n", "Jan \u{1F600} \u{1F680}", 0, false, &Letterheads::default()).unwrap();
        let d = tmp("emoji");
        let p = d.join("e.pdf");
        std::fs::write(&p, &r.pdf).unwrap();
        let fonts = String::from_utf8(Command::new("pdffonts").arg(&p).output().unwrap().stdout).unwrap();
        assert!(fonts.contains("NotoEmoji"), "{fonts}");
        let _ = std::fs::remove_dir_all(d);
    }
}
