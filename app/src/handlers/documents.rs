//! Eigenaar: BE3. Documenten: lijst, download, printen, papier getekend, scan, controle.
//! Bevat ook de gedeelde PDF-hulpen (`support`) voor uitgifte, inname en instellingen.
use crate::web::{AppError, AppState, Issuer, Reader, flash, redirect};
use axum::{
    Router,
    extract::{Multipart, Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::documents::{DocStatus, Document, DocumentFilter};
use serde::Deserialize;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/documents", get(list))
        .route("/documents/{id}/pdf", get(pdf))
        .route("/documents/{id}/print", post(print))
        .route("/documents/{id}/signed-paper", post(signed_paper))
        .route("/documents/{id}/scan", get(scan_download).post(scan_upload))
        .route("/documents/{id}/verify", post(verify))
}

/// Gedeelde hulpen: PDF bouwen, opslaan, printen, handtekening decoderen.
pub mod support {
    use super::*;
    use db::issues::Condition;
    use std::{collections::BTreeMap, path::PathBuf, time::Instant};

    /// JSON → minijinja-context.
    pub fn jv(v: &serde_json::Value) -> minijinja::Value {
        minijinja::Value::from(minijinja::value::Serde(v))
    }

    pub fn issuer_name(u: &db::users::User) -> String {
        if u.display_name.trim().is_empty() {
            u.username.clone()
        } else {
            u.display_name.clone()
        }
    }

    pub const MAX_SIGNATURE: usize = 1024 * 1024;

    /// UI-taal van een gebruiker: gebruiker → installatie → en.
    pub async fn ui_lang(st: &AppState, user: &db::users::User) -> String {
        if let Some(l) = user.lang.as_deref().filter(|l| st.i18n.has_lang(l)) {
            return l.to_string();
        }
        match db::settings::get(&st.pool, "ui.default_lang").await {
            Ok(Some(l)) if st.i18n.has_lang(&l) => l,
            _ => crate::i18n::DEFAULT_LANG.to_string(),
        }
    }

    /// Documenttaal: gekozen taal, anders de voorkeurstaal van de medewerker, anders de installatietaal.
    pub async fn doc_lang(
        st: &AppState,
        chosen: Option<&str>,
        emp: &db::employees::Employee,
    ) -> String {
        let ok = |l: &str| st.i18n.has_lang(l);
        if let Some(l) = chosen.filter(|l| ok(l)) {
            return l.to_string();
        }
        if let Some(l) = emp
            .preferred_lang
            .as_deref()
            .and_then(|l| l.get(..2))
            .map(str::to_lowercase)
            .filter(|l| ok(l))
        {
            return l;
        }
        match db::settings::get(&st.pool, "ui.default_lang").await {
            Ok(Some(l)) if ok(&l) => l,
            _ => crate::i18n::DEFAULT_LANG.to_string(),
        }
    }

    pub fn cond_str(c: Condition) -> &'static str {
        match c {
            Condition::Good => "good",
            Condition::Damaged => "damaged",
            Condition::Defective => "defective",
            Condition::Missing => "missing",
        }
    }
    pub fn parse_cond(s: &str, allow_missing: bool) -> Option<Condition> {
        match s {
            "good" => Some(Condition::Good),
            "damaged" => Some(Condition::Damaged),
            "defective" => Some(Condition::Defective),
            "missing" if allow_missing => Some(Condition::Missing),
            _ => None,
        }
    }

    pub fn qpdf_path(st: &AppState) -> PathBuf {
        if !st.cfg.paths.qpdf.is_empty() {
            return PathBuf::from(&st.cfg.paths.qpdf);
        }
        let name = if cfg!(windows) { "qpdf.exe" } else { "qpdf" };
        std::env::current_exe()
            .ok()
            .and_then(|e| {
                e.parent()
                    .map(|p| p.join("third-party").join("qpdf").join("bin").join(name))
            })
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("qpdf"))
    }

    pub fn data_path(st: &AppState, rel: &str) -> Result<PathBuf, AppError> {
        let p = std::path::Path::new(rel);
        if p.is_absolute()
            || p.components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(AppError::Invalid("error.invalid_path".into()));
        }
        Ok(st.cfg.paths.data_dir.join(p))
    }

    /// Geüpload briefpapier. Alleen debug-builds vallen terug op de AmusedCrow-testbestanden (SPEC §8.3: nooit als klantstandaard).
    pub async fn letterheads(st: &AppState) -> Result<docs::Letterheads, AppError> {
        let mut lh = docs::Letterheads::default();
        for l in db::documents::letterheads(&st.pool).await? {
            let p = data_path(st, &l.file_path)?;
            match l.kind {
                db::documents::LetterheadKind::First => lh.first = Some(p),
                db::documents::LetterheadKind::Continuation => lh.continuation = Some(p),
            }
        }
        if cfg!(debug_assertions) {
            let dir = std::env::var_os("CROVUS_DEV_LETTERHEAD_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| "dev-assets".into());
            let (f, c) = (
                dir.join("amusedcrow-briefpapier-eerste-pagina.pdf"),
                dir.join("amusedcrow-vervolgpapier.pdf"),
            );
            if lh.first.is_none() && f.is_file() && lh.continuation.is_none() && c.is_file() {
                lh = docs::Letterheads {
                    first: Some(f),
                    continuation: Some(c),
                };
            }
        }
        Ok(lh)
    }

    pub fn date_in(st: &AppState, lang: &str, ts: &str) -> String {
        let (d, dt) = (
            st.i18n.t(lang, "format.date", &[]),
            st.i18n.t(lang, "format.datetime", &[]),
        );
        crate::web::format_time(ts, &d, &dt, false)
    }

    /// Placeholderwaarden (SPEC §8.1) in de documenttaal.
    pub async fn values(
        st: &AppState,
        lang: &str,
        emp: &db::employees::Employee,
        issuer: &str,
        reference: &str,
    ) -> Result<BTreeMap<String, String>, AppError> {
        let m = values_unchecked(st, lang, emp, issuer, reference).await?;
        // B-007: zonder bedrijfsnaam geen overeenkomst (kapotte zinnen in de PDF).
        if m["company_name"].trim().is_empty() {
            return Err(AppError::Invalid("error.company_name_missing".into()));
        }
        Ok(m)
    }

    /// Als `values`, maar zonder bedrijfsnaam-controle (voorbeelden in de instellingen).
    pub async fn values_unchecked(
        st: &AppState,
        lang: &str,
        emp: &db::employees::Employee,
        issuer: &str,
        reference: &str,
    ) -> Result<BTreeMap<String, String>, AppError> {
        let s = db::settings::get_all(&st.pool).await?;
        let get = |k: &str| s.get(k).cloned().unwrap_or_default();
        let days: i64 = get("retention.days").parse().unwrap_or(0);
        let retention = if days > 0 {
            st.i18n
                .t(lang, "pdf.retention_days", &[("n", days.to_string())])
        } else {
            st.i18n.t(lang, "pdf.retention_none", &[])
        };
        let date = date_in(st, lang, &db::now());
        let mut m = BTreeMap::new();
        for (k, v) in [
            ("employee_name", emp.name.clone()),
            (
                "employee_id",
                emp.employee_number.clone().unwrap_or_default(),
            ),
            ("department", emp.department.clone().unwrap_or_default()),
            ("company_name", get("company.name")),
            ("location", get("company.location")),
            ("issue_date", date.clone()),
            ("return_date", date),
            ("issuer_name", issuer.to_string()),
            ("reference", reference.to_string()),
            ("retention_period", retention),
        ] {
            m.insert(k.to_string(), v);
        }
        Ok(m)
    }

    #[allow(clippy::too_many_arguments)] // ponytail: platte invoer uit twee verschillende structs (Asset/IssueItem)
    pub fn doc_item(
        st: &AppState,
        lang: &str,
        key: Option<&str>,
        type_name: &str,
        brand: &str,
        model: &str,
        serial: Option<&str>,
        tag: Option<&str>,
        cond: Condition,
        note: &str,
    ) -> docs::DocItem {
        docs::DocItem {
            type_name: key
                .map(|k| st.i18n.t(lang, &format!("asset_type.{k}"), &[]))
                .unwrap_or_else(|| type_name.to_string()),
            brand_model: format!("{brand} {model}").trim().to_string(),
            serial_number: serial.unwrap_or_default().to_string(),
            asset_tag: tag.unwrap_or_default().to_string(),
            condition: st
                .i18n
                .t(lang, &format!("condition.{}", cond_str(cond)), &[]),
            note: note.to_string(),
            extra: String::new(),
        }
    }

    /// B-005: ingevulde eigen velden van een asset als één regel ("Label: waarde · Label: waarde").
    pub async fn extra_line(st: &AppState, lang: &str, asset_id: i64) -> String {
        use db::assets::FieldKind;
        let Ok(fields) = db::assets::field_values(&st.pool, asset_id).await else {
            return String::new();
        };
        fields
            .into_iter()
            .filter_map(|f| {
                let v = f.value.filter(|v| !v.trim().is_empty())?;
                let v = match f.def.kind {
                    FieldKind::Bool => st.i18n.t(lang, if v == "1" { "yes" } else { "no" }, &[]),
                    FieldKind::Number if lang != "en" => v.replace('.', ","),
                    _ => v,
                };
                Some(format!("{}: {v}", f.def.label))
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// `data:image/png;base64,...` → PNG-bytes. Err = i18n-sleutel. Lege invoer = `error.signature_missing`.
    pub fn decode_signature(data_url: &str) -> Result<Vec<u8>, &'static str> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let s = data_url.trim();
        if s.is_empty() {
            return Err("error.signature_missing");
        }
        let b64 = s
            .strip_prefix("data:image/png;base64,")
            .ok_or("error.signature_invalid")?;
        if b64.len() > MAX_SIGNATURE * 4 / 3 + 8 {
            return Err("error.signature_invalid");
        }
        let png = STANDARD
            .decode(b64)
            .map_err(|_| "error.signature_invalid")?;
        if png.len() > MAX_SIGNATURE {
            return Err("error.signature_invalid");
        }
        // B-008: geldige PNG en niet (vrijwel) leeg/transparant.
        docs::check_signature(&png).map_err(|e| match e.to_string().as_str() {
            "error.signature_missing" => "error.signature_missing",
            _ => "error.signature_invalid",
        })?;
        Ok(png)
    }

    pub struct DocJob {
        pub template: String,
        pub values: BTreeMap<String, String>,
        pub items: Vec<docs::DocItem>,
        pub texts: BTreeMap<String, String>,
        pub signature: Option<Vec<u8>>,
        pub letterheads: docs::Letterheads,
        pub qpdf: PathBuf,
    }
    impl DocJob {
        pub async fn new(
            st: &AppState,
            lang: &str,
            template: String,
            values: BTreeMap<String, String>,
            items: Vec<docs::DocItem>,
            signature: Option<Vec<u8>>,
        ) -> Result<Self, AppError> {
            Ok(Self {
                template,
                values,
                items,
                texts: st.i18n.section(lang, "pdf."),
                signature,
                letterheads: letterheads(st).await?,
                qpdf: qpdf_path(st),
            })
        }
        /// Rendert in een blocking-thread.
        pub async fn render(self) -> Result<docs::Rendered, AppError> {
            tokio::task::spawn_blocking(move || {
                docs::render(&docs::DocInput {
                    template: &self.template,
                    values: &self.values,
                    items: &self.items,
                    texts: &self.texts,
                    signature_png: self.signature.as_deref(),
                    letterheads: &self.letterheads,
                    qpdf: &self.qpdf,
                })
            })
            .await
            .map_err(|e| AppError::Internal(e.into()))?
            .map_err(|e| {
                // Sleutelfouten van docs (bv. error.company_name_missing) zijn gebruikersfouten, geen 500.
                let m = e.to_string();
                if m.starts_with("error.") && !m.contains(' ') {
                    AppError::Invalid(m)
                } else {
                    AppError::Internal(e)
                }
            })
        }
    }

    pub struct Stored {
        pub rel: String,
        pub abs: PathBuf,
        pub sha256: String,
        pub render_ms: u128,
    }

    /// Stap 3-4 van SPEC §8.3: renderen en atomair wegschrijven naar documents/<jjjj>/<mm>/<ref>.pdf.
    pub async fn render_and_store(
        st: &AppState,
        job: DocJob,
        reference: &str,
    ) -> Result<Stored, AppError> {
        let t = Instant::now();
        let r = job.render().await?;
        let render_ms = t.elapsed().as_millis();
        let now = db::now();
        let rel = format!("documents/{}/{}/{reference}.pdf", &now[0..4], &now[5..7]);
        let abs = data_path(st, &rel)?;
        let (a, bytes) = (abs.clone(), r.pdf);
        tokio::task::spawn_blocking(move || docs::write_atomic(&a, &bytes))
            .await
            .map_err(|e| AppError::Internal(e.into()))?
            .map_err(|e| {
                if e.raw_os_error() == Some(28) {
                    AppError::Disk
                } else {
                    AppError::Internal(e.into())
                }
            })?;
        Ok(Stored {
            rel,
            abs,
            sha256: r.sha256,
            render_ms,
        })
    }

    /// Print een bestaand document naar de ingestelde printer en schrijft de auditregel.
    pub async fn print_file(
        st: &AppState,
        actor: &db::Actor,
        doc_id: i64,
        abs: PathBuf,
    ) -> anyhow::Result<()> {
        let printer = db::settings::get(&st.pool, "print.printer")
            .await?
            .unwrap_or_default();
        let res = tokio::task::spawn_blocking(move || docs::print_pdf(&abs, &printer)).await?;
        match res {
            Ok(()) => {
                db::audit::record(
                    &st.pool,
                    actor,
                    "document.print",
                    "document",
                    Some(doc_id),
                    serde_json::json!({}),
                )
                .await?;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), doc_id, "printen mislukt");
                Err(e)
            }
        }
    }

    /// Is `ts` (ISO 8601 UTC) minder dan 10 minuten oud?
    pub fn is_recent(ts: &str) -> bool {
        ts.parse::<jiff::Timestamp>()
            .map(|t| (jiff::Timestamp::now().as_second() - t.as_second()).abs() < 600)
            .unwrap_or(false)
    }

    /// Absoluut pad van een document + de pagina waar het bij hoort.
    pub fn doc_home(d: &Document) -> String {
        match (d.issue_id, d.return_id) {
            (Some(i), _) => format!("/issues/{i}"),
            (_, Some(r)) => format!("/returns/{r}"),
            _ => "/documents".into(),
        }
    }
}
use support::*;

#[derive(Deserialize)]
struct ListQ {
    status: Option<String>,
    page: Option<i64>,
}

const STATUSES: [&str; 4] = [
    "pending",
    "signed_screen",
    "signed_paper",
    "signed_paper_scan",
];

fn parse_status(s: &str) -> Option<DocStatus> {
    match s {
        "pending" => Some(DocStatus::Pending),
        "signed_screen" => Some(DocStatus::SignedScreen),
        "signed_paper" => Some(DocStatus::SignedPaper),
        "signed_paper_scan" => Some(DocStatus::SignedPaperScan),
        _ => None,
    }
}

async fn list(
    State(st): State<AppState>,
    _me: Reader,
    headers: axum::http::HeaderMap,
    Query(q): Query<ListQ>,
) -> Result<Response, AppError> {
    let status_s = q.status.clone().filter(|s| parse_status(s).is_some());
    let page = q.page.unwrap_or(1).max(1);
    let filter = DocumentFilter {
        status: status_s.as_deref().and_then(parse_status),
        employee_id: None,
        limit: 50,
        offset: (page - 1) * 50,
    };
    let (documents, total) = db::documents::list(&st.pool, &filter).await?;
    // ponytail: de lijstsjabloon gebruikt hx-select="#doc-rows"; die zit alleen in de volledige pagina, dus altijd volledig terug.
    let _ = crate::web::is_partial(&headers);
    let ctx = serde_json::json!({
        "documents": documents, "total": total, "page": page, "pages": ((total + 49) / 50).max(1),
        "status": status_s.unwrap_or_default(), "statuses": STATUSES, "nav": "documents",
    });
    Ok(st
        .render("pages/documents/list.html", support::jv(&ctx))?
        .into_response())
}

fn pdf_response(bytes: Vec<u8>, name: &str, ctype: &str, inline: bool) -> Response {
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    (
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "{}; filename=\"{safe}\"",
                    if inline { "inline" } else { "attachment" }
                ),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        bytes,
    )
        .into_response()
}

async fn read_file(path: std::path::PathBuf) -> Result<Vec<u8>, AppError> {
    tokio::fs::read(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AppError::NotFound
        } else {
            AppError::Internal(e.into())
        }
    })
}

async fn pdf(
    State(st): State<AppState>,
    _me: Reader,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let d = db::documents::get(&st.pool, id).await?;
    let bytes = read_file(data_path(&st, &d.file_path)?).await?;
    Ok(pdf_response(
        bytes,
        &format!("{}.pdf", d.reference),
        "application/pdf",
        true,
    ))
}

async fn print(
    State(st): State<AppState>,
    me: Issuer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let d = db::documents::get(&st.pool, id).await?;
    let lang = ui_lang(&st, &me.user).await;
    let ok = print_file(&st, &me.actor(), id, data_path(&st, &d.file_path)?)
        .await
        .is_ok();
    let message = st.i18n.t(
        &lang,
        if ok {
            "documents.print_ok"
        } else {
            "error.printer"
        },
        &[],
    );
    let ctx = serde_json::json!({ "ok": ok, "message": message });
    Ok(st
        .render("pages/documents/_print_result.html", support::jv(&ctx))?
        .into_response())
}

async fn signed_paper(
    State(st): State<AppState>,
    me: Issuer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    db::documents::mark_signed_paper(&st.pool, &me.actor(), id).await?;
    let d = db::documents::get(&st.pool, id).await?;
    Ok(redirect(&doc_home(&d)))
}

async fn scan_download(
    State(st): State<AppState>,
    _me: Reader,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let d = db::documents::get(&st.pool, id).await?;
    let rel = d.scan_path.clone().ok_or(AppError::NotFound)?;
    let bytes = read_file(data_path(&st, &rel)?).await?;
    let ctype = scan_type(&bytes)
        .map(|(t, _)| t)
        .unwrap_or("application/octet-stream");
    Ok(pdf_response(
        bytes,
        rel.rsplit('/').next().unwrap_or("scan"),
        ctype,
        false,
    ))
}

/// Type op magic bytes (nooit op de bestandsnaam van de client): (mime, extensie).
fn scan_type(b: &[u8]) -> Option<(&'static str, &'static str)> {
    if b.starts_with(b"%PDF-") {
        Some(("application/pdf", "pdf"))
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "jpg"))
    } else if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(("image/png", "png"))
    } else {
        None
    }
}

async fn scan_upload(
    State(st): State<AppState>,
    me: Issuer,
    Path(id): Path<i64>,
    mut mp: Multipart,
) -> Result<Response, AppError> {
    let d = db::documents::get(&st.pool, id).await?;
    let max = st.cfg.server.max_upload_mb.max(1) * 1024 * 1024;
    let mut data: Option<Vec<u8>> = None;
    while let Some(field) = mp
        .next_field()
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    {
        if field.name() == Some("scan") {
            let b = field
                .bytes()
                .await
                .map_err(|_| AppError::Invalid("error.upload_too_large".into()))?;
            data = Some(b.to_vec());
        }
    }
    let home = doc_home(&d);
    let fail = |key: &str| flash(redirect(&home), "error", key, &[]);
    let Some(bytes) = data.filter(|b| !b.is_empty()) else {
        return Ok(fail("error.required"));
    };
    if bytes.len() > max {
        return Ok(fail("error.upload_too_large"));
    }
    let Some((_, ext)) = scan_type(&bytes) else {
        return Ok(fail("error.upload_type"));
    };
    if !matches!(d.status, DocStatus::Pending | DocStatus::SignedPaper) {
        return Err(AppError::Invalid("error.invalid_document".into()));
    }
    let rel = format!(
        "{}.scan.{ext}",
        d.file_path.strip_suffix(".pdf").unwrap_or(&d.file_path)
    );
    let abs = data_path(&st, &rel)?;
    let sha = docs::sha256_hex(&bytes);
    let a = abs.clone();
    tokio::task::spawn_blocking(move || docs::write_atomic(&a, &bytes))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(|e| AppError::Internal(e.into()))?;
    if let Err(e) = db::documents::attach_scan(&st.pool, &me.actor(), id, &rel, &sha).await {
        let _ = tokio::fs::remove_file(&abs).await; // bestand eerst, bij DB-fout wissen (SPEC §9.1)
        return Err(e.into());
    }
    Ok(flash(redirect(&home), "ok", "documents.scan_saved", &[]))
}

async fn verify(
    State(st): State<AppState>,
    _me: Reader,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let d = db::documents::get(&st.pool, id).await?;
    let actual = match tokio::fs::read(data_path(&st, &d.file_path)?).await {
        Ok(b) => docs::sha256_hex(&b),
        Err(_) => "-".to_string(),
    };
    let ctx = serde_json::json!({ "ok": actual == d.sha256, "stored": d.sha256, "actual": actual });
    Ok(st
        .render("pages/documents/_verify_result.html", support::jv(&ctx))?
        .into_response())
}
