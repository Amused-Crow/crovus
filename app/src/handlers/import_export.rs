//! Eigenaar: BE2. Import van assets (CSV, XLSX/XLS) in drie stappen met voorvertoning en foutrapport per regel,
//! en CSV-export van overzichten.
//!
//! Stappen: upload → bestand wordt in `<data_dir>/tmp/import-<token>.json` bewaard (alleen een willekeurig token gaat
//! heen en weer) → kolomkoppeling → dry-run (`db::assets::import(.., true)`) → bevestigen (echte import).
use super::employees::{Me, glue};
use crate::web::{AppError, AppState};
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use db::{
    assets::{AssetFilter, AssetStatus, ImportReport, ImportRow},
    users::Role,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Cursor, path::PathBuf};

pub fn routes() -> Router<AppState> {
    Router::new()
        // Bovengrens op de body; de echte grens (`server.max_upload_mb`) wordt tijdens het lezen afgedwongen.
        .route(
            "/import",
            get(form)
                .post(upload)
                .layer(DefaultBodyLimit::max(256 << 20)),
        )
        .route("/import/mapping", post(preview))
        .route("/import/confirm", post(confirm))
        .route("/export/assets.csv", get(assets_csv))
        .route("/export/history.csv", get(history_csv))
}

/// Velden van `ImportRow` die gekoppeld kunnen worden (volgorde = volgorde in het scherm).
const TARGETS: &[&str] = &[
    "type_name",
    "brand",
    "model",
    "serial_number",
    "imei",
    "asset_tag",
    "purchase_date",
    "status",
    "notes",
    "holder",
];
const MAX_ROWS: usize = 20_000;

// ---------- bestand lezen ----------

#[derive(Debug, PartialEq)]
enum ParseError {
    Unreadable,
    Empty,
    TooLong,
}
impl ParseError {
    fn key(&self) -> &'static str {
        match self {
            ParseError::Unreadable => "import.err_unreadable",
            ParseError::Empty => "import.err_empty",
            ParseError::TooLong => "import.err_too_long",
        }
    }
}

/// Excel-serienummer (1900-stelsel) → 'YYYY-MM-DD'. ponytail: geen 1904-werkboeken.
fn serial_to_date(serial: f64) -> Option<String> {
    if !(1.0..2_958_466.0).contains(&serial) {
        return None;
    }
    civil(serial.floor() as i64 - 25_569) // dagen sinds 1970-01-01
}

/// Dagen sinds 1970-01-01 → 'YYYY-MM-DD' (Hinnant).
fn civil(days: i64) -> Option<String> {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// Tabel met per rij het regelnummer in het bronbestand (bij Excel: rijnummer), ook als lege regels zijn weggelaten.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Table {
    lines: Vec<usize>,
    rows: Vec<Vec<String>>,
}

type RawRows = Vec<(usize, Vec<String>)>;

fn xlsx_rows(bytes: &[u8]) -> Result<RawRows, ParseError> {
    use calamine::{Data, Reader};
    let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|_| ParseError::Unreadable)?;
    // Eerste werkblad met inhoud.
    let range = (0..wb.sheet_names().len())
        .filter_map(|i| wb.worksheet_range_at(i)?.ok())
        .find(|r| !r.is_empty())
        .ok_or(ParseError::Empty)?;
    let cell = |c: &Data| match c {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"), // serienummer 1234 niet "1234.0"
        Data::Int(i) => i.to_string(),
        Data::DateTime(d) => serial_to_date(d.as_f64()).unwrap_or_default(),
        other => other.to_string().trim().to_string(),
    };
    let first_row = range.start().map_or(0, |(r, _)| r as usize);
    let mut out = vec![];
    for (i, r) in range.rows().enumerate() {
        if out.len() > MAX_ROWS {
            return Err(ParseError::TooLong);
        }
        out.push((first_row + i + 1, r.iter().map(cell).collect()));
    }
    Ok(out)
}

fn csv_rows(bytes: &[u8]) -> Result<RawRows, ParseError> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        // ponytail: geen UTF-8 → Excel-CSV in Windows-1252; Latin-1 plus de euro volstaat.
        Err(_) => bytes
            .iter()
            .map(|&b| if b == 0x80 { '€' } else { b as char })
            .collect(),
    };
    if text.contains('\0') {
        return Err(ParseError::Unreadable);
    }
    let first = text.lines().next().unwrap_or("");
    let delim = b";,\t"
        .iter()
        .copied()
        .max_by_key(|d| first.bytes().filter(|b| b == d).count())
        .unwrap_or(b',');
    let mut rd = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut out = vec![];
    for rec in rd.records() {
        if out.len() > MAX_ROWS {
            return Err(ParseError::TooLong);
        }
        let rec = rec.map_err(|_| ParseError::Unreadable)?;
        // De csv-crate slaat lege regels over en telt ze niet mee in `position().line()`: tel zelf de
        // regeleinden vóór de bytepositie van dit record (fysieke regel in het bestand).
        let line = rec.position().map_or(out.len() + 1, |p| {
            let bytes = text.as_bytes();
            // De positie kan nog vóór de overgeslagen lege regels liggen: schuif door naar het eerste teken.
            let mut at = (p.byte() as usize).min(bytes.len());
            while at < bytes.len() && matches!(bytes[at], b'\n' | b'\r') {
                at += 1;
            }
            bytes[..at].iter().filter(|b| **b == b'\n').count() + 1
        });
        out.push((line, rec.iter().map(|c| c.trim().to_string()).collect()));
    }
    Ok(out)
}

/// CSV of Excel, bepaald op de bytes (niet op de bestandsnaam). Lege regels vervallen; eerste regel = kopregel.
fn read_table(bytes: &[u8]) -> Result<Table, ParseError> {
    let is_excel = bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]);
    let mut rows = if is_excel {
        xlsx_rows(bytes)?
    } else {
        csv_rows(bytes)?
    };
    rows.retain(|(_, r)| r.iter().any(|c| !c.is_empty()));
    if rows.len() < 2 {
        return Err(ParseError::Empty);
    }
    let (lines, rows) = rows.into_iter().unzip();
    Ok(Table { lines, rows })
}

// ---------- kolomkoppeling ----------

fn norm(h: &str) -> String {
    h.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Herkent kopteksten (NL/EN/DE). Elke kolom hoogstens één keer.
fn detect(headers: &[String]) -> BTreeMap<&'static str, usize> {
    let names: &[(&str, &[&str])] = &[
        (
            "type_name",
            &[
                "type",
                "assettype",
                "soort",
                "categorie",
                "category",
                "typ",
                "art",
                "apparaat",
                "device",
                "devicetype",
                "producttype",
            ],
        ),
        (
            "brand",
            &[
                "brand",
                "merk",
                "marke",
                "make",
                "fabrikant",
                "manufacturer",
                "hersteller",
            ],
        ),
        (
            "model",
            &["model", "modell", "modelnaam", "modelnumber", "typenummer"],
        ),
        (
            "serial_number",
            &[
                "serial",
                "serialnumber",
                "serienummer",
                "seriennummer",
                "sn",
                "serialno",
                "serienr",
                "sernr",
                "serie",
                "serialnr",
            ],
        ),
        ("imei", &["imei", "imeinummer", "imeinr", "imei1"]),
        (
            "asset_tag",
            &[
                "assettag",
                "tag",
                "asset",
                "assetid",
                "assetnummer",
                "assetnr",
                "inventarisnummer",
                "inventarisnr",
                "label",
                "barcode",
                "inventarnummer",
                "inventory",
                "inventorynumber",
            ],
        ),
        (
            "purchase_date",
            &[
                "purchasedate",
                "aankoopdatum",
                "aanschafdatum",
                "aankoop",
                "kaufdatum",
                "anschaffungsdatum",
                "purchased",
                "dateofpurchase",
                "datum",
            ],
        ),
        ("status", &["status", "state", "toestand", "zustand"]),
        (
            "notes",
            &[
                "notes",
                "notities",
                "notitie",
                "opmerking",
                "opmerkingen",
                "toelichting",
                "bemerkung",
                "bemerkungen",
                "notizen",
                "remarks",
                "comment",
                "comments",
                "memo",
            ],
        ),
        (
            "holder",
            &[
                "holder",
                "heldby",
                "user",
                "gebruiker",
                "medewerker",
                "uitgegevenaan",
                "employee",
                "assignedto",
                "mitarbeiter",
                "ausgegebenan",
                "medewerkeremail",
                "email",
                "personeelsnummer",
                "employeenumber",
                "employeeid",
            ],
        ),
    ];
    let normed: Vec<String> = headers.iter().map(|h| norm(h)).collect();
    let mut taken = vec![false; headers.len()];
    let mut out = BTreeMap::new();
    for (target, syn) in names {
        if let Some(i) = normed
            .iter()
            .enumerate()
            .position(|(i, h)| !taken[i] && syn.contains(&h.as_str()))
        {
            taken[i] = true;
            out.insert(*target, i);
        }
    }
    out
}

// ---------- waarden normaliseren ----------

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 'YYYY-MM-DD', 'D-M-YYYY' (ook / en .), met of zonder tijd, of een Excel-serienummer. Leeg blijft leeg.
/// Dag-eerst bij dubbelzinnigheid (NL/DE/EU). Err = niet te lezen.
fn norm_date(s: &str) -> Result<String, ()> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.len() >= 5
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && !s.contains(['-', '/'])
        && let Some(n) = s.parse::<f64>().ok().filter(|n| *n >= 20_000.0)
    {
        return serial_to_date(n).ok_or(());
    }
    let date_part = s.split(['T', ' ']).next().unwrap_or(s);
    let parts: Vec<&str> = date_part.split(['-', '/', '.']).collect();
    let [a, b, c] = parts[..] else { return Err(()) };
    let num = |x: &str| x.parse::<u32>().map_err(|_| ());
    let (y, m, d) = if a.len() == 4 {
        (num(a)?, num(b)?, num(c)?)
    } else if c.len() == 4 || c.len() == 2 {
        let y = num(c)?;
        (if c.len() == 2 { 2000 + y } else { y }, num(b)?, num(a)?)
    } else {
        return Err(());
    };
    if !(1980..=2100).contains(&y)
        || !(1..=12).contains(&m)
        || d < 1
        || d > days_in_month(y as i32, m)
    {
        return Err(());
    }
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}

/// Leeg → leeg (= beschikbaar). Interne namen en NL/EN/DE-labels → de interne waarde.
fn norm_status(s: &str) -> Result<String, ()> {
    let n = norm(s);
    let v = match n.as_str() {
        "" if s.trim().is_empty() => "",
        "available" | "beschikbaar" | "instock" | "invoorraad" | "voorraad" | "verfugbar"
        | "verfügbar" | "vrij" => "available",
        "issued" | "uitgegeven" | "ingebruik" | "inuse" | "ausgegeben" | "inverwendung" => "issued",
        "defective" | "defect" | "kapot" | "broken" | "defekt" => "defective",
        "retired" | "afgevoerd" | "afgeschreven" | "ausgemustert" | "entsorgt" => "retired",
        "lost" | "kwijt" | "verloren" | "zoek" | "vermisst" => "lost",
        _ => return Err(()),
    };
    Ok(v.to_string())
}

/// Tabel + koppeling → importregels. Regels met een onleesbare datum of status gaan niet naar de db maar naar `errors`.
/// `line` = regelnummer in het bronbestand (kopregel = 1).
fn build_rows(
    table: &Table,
    mapping: &BTreeMap<String, usize>,
) -> (Vec<ImportRow>, Vec<(usize, String)>) {
    let (mut rows, mut errors) = (vec![], vec![]);
    for (r, &line) in table.rows.iter().zip(&table.lines).skip(1) {
        let get = |t: &str| {
            mapping
                .get(t)
                .and_then(|&c| r.get(c))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let date = norm_date(&get("purchase_date"));
        let status = norm_status(&get("status"));
        match (date, status) {
            (Ok(purchase_date), Ok(status)) => rows.push(ImportRow {
                line,
                type_name: get("type_name"),
                brand: get("brand"),
                model: get("model"),
                serial_number: get("serial_number"),
                imei: get("imei"),
                asset_tag: get("asset_tag"),
                purchase_date,
                status,
                notes: get("notes"),
                holder: get("holder"),
            }),
            (Err(()), _) => errors.push((line, "import.err_date".into())),
            (_, Err(())) => errors.push((line, "import.err_status".into())),
        }
    }
    (rows, errors)
}

// ---------- tijdelijke opslag tussen de stappen ----------

fn tmp_dir(st: &AppState) -> PathBuf {
    st.cfg.paths.data_dir.join("tmp")
}

/// Alleen 32 hex-tekens: nooit een pad uit het verzoek.
fn token_ok(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn token_path(st: &AppState, token: &str) -> Option<PathBuf> {
    token_ok(token).then(|| tmp_dir(st).join(format!("import-{token}.json")))
}

async fn store(st: &AppState, table: &Table) -> Result<String, AppError> {
    let dir = tmp_dir(st);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    // Oude resten opruimen (ponytail: bij elke upload; geen aparte job).
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let old = e
                .metadata()
                .await
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|a| a.as_secs() > 86_400);
            if old && e.file_name().to_string_lossy().starts_with("import-") {
                let _ = tokio::fs::remove_file(e.path()).await;
            }
        }
    }
    // ponytail: unieke naam, geen geheim: de route is alleen voor beheerders, en die mogen elke import toch al.
    // (db::new_reference is OS-random; app heeft geen eigen getrandom-dependency.)
    use sha2::{Digest, Sha256};
    let seed = format!(
        "{}{:?}",
        db::new_reference('T'),
        std::time::SystemTime::now()
    );
    let token = hex::encode(&Sha256::digest(seed.as_bytes())[..16]);
    let json = serde_json::to_vec(table).map_err(|e| AppError::Internal(e.into()))?;
    let path = tmp_dir(st).join(format!("import-{token}.json"));
    tokio::fs::write(&path, json)
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    Ok(token)
}

async fn load(st: &AppState, token: &str) -> Option<Table> {
    let bytes = tokio::fs::read(token_path(st, token)?).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

// ---------- handlers: import ----------

async fn form_page(
    st: &AppState,
    me: &Me,
    status: StatusCode,
    errors: serde_json::Value,
) -> Result<Response, AppError> {
    let html = glue::render(
        st,
        me,
        "settings",
        "pages/import/form.html",
        serde_json::json!({ "errors": errors }),
    )
    .await?;
    Ok((status, html).into_response())
}

async fn form(State(st): State<AppState>, me: Me) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    form_page(&st, &me, StatusCode::OK, serde_json::json!({})).await
}

async fn upload(
    State(st): State<AppState>,
    me: Me,
    mut mp: Multipart,
) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let max = st.cfg.server.max_upload_mb.max(1) * 1024 * 1024;
    let mut data: Option<Vec<u8>> = None;
    while let Some(mut field) = mp
        .next_field()
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let mut buf = vec![];
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|e| AppError::Internal(e.into()))?
        {
            if buf.len() + chunk.len() > max {
                return form_page(
                    &st,
                    &me,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    serde_json::json!({ "file": "error.upload_too_large" }),
                )
                .await;
            }
            buf.extend_from_slice(&chunk);
        }
        data = Some(buf);
    }
    let Some(bytes) = data.filter(|b| !b.is_empty()) else {
        return form_page(
            &st,
            &me,
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({ "file": "error.required" }),
        )
        .await;
    };
    // Parsen kost CPU (grote XLSX): niet op de async-thread.
    let table = match tokio::task::spawn_blocking(move || read_table(&bytes))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    {
        Ok(t) => t,
        Err(e) => {
            return form_page(
                &st,
                &me,
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({ "file": e.key() }),
            )
            .await;
        }
    };
    let token = store(&st, &table).await?;
    mapping_page(&st, &me, &token, &table, detect(&table.rows[0])).await
}

async fn mapping_page(
    st: &AppState,
    me: &Me,
    token: &str,
    table: &Table,
    mapping: BTreeMap<&'static str, usize>,
) -> Result<Response, AppError> {
    let headers: Vec<String> = table.rows[0]
        .iter()
        .enumerate()
        .map(|(i, h)| {
            if h.is_empty() {
                format!("#{}", i + 1)
            } else {
                h.chars().take(100).collect()
            }
        })
        .collect();
    let data = serde_json::json!({
        "token": token, "headers": headers, "sample": table.rows.iter().skip(1).take(5).collect::<Vec<_>>(),
        "targets": TARGETS, "mapping": mapping,
    });
    Ok(
        glue::render(st, me, "settings", "pages/import/mapping.html", data)
            .await?
            .into_response(),
    )
}

/// `map_<veld>` = kolomindex of leeg. Onbekende velden en indices buiten het bestand worden genegeerd.
fn read_mapping(f: &[(String, String)], columns: usize) -> BTreeMap<String, usize> {
    f.iter()
        .filter_map(|(k, v)| {
            let t = k.strip_prefix("map_")?;
            let target = TARGETS.iter().find(|x| **x == t)?;
            let i: usize = v.trim().parse().ok().filter(|i| *i < columns)?;
            Some((target.to_string(), i))
        })
        .collect()
}

fn field<'a>(f: &'a [(String, String)], k: &str) -> &'a str {
    f.iter()
        .rev()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

/// Dry-run: foutrapport zonder iets op te slaan.
async fn run(
    st: &AppState,
    me: &Me,
    table: &Table,
    mapping: &BTreeMap<String, usize>,
    dry: bool,
) -> Result<ImportReport, AppError> {
    let (rows, pre) = build_rows(table, mapping);
    let mut report = db::assets::import(&st.pool, &me.actor(), &rows, dry).await?;
    report.errors.extend(pre);
    report.errors.sort_by_key(|e| e.0);
    Ok(report)
}

async fn preview(
    State(st): State<AppState>,
    me: Me,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let token = field(&f, "token");
    let Some(table) = load(&st, token).await else {
        return Ok(Redirect::to("/import").into_response()); // token verlopen of onbekend
    };
    let mapping = read_mapping(&f, table.rows[0].len());
    let report = run(&st, &me, &table, &mapping, true).await?;
    let data = serde_json::json!({ "token": token, "mapping": mapping, "report": report });
    Ok(
        glue::render(&st, &me, "settings", "pages/import/preview.html", data)
            .await?
            .into_response(),
    )
}

async fn confirm(
    State(st): State<AppState>,
    me: Me,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let token = field(&f, "token");
    let Some(table) = load(&st, token).await else {
        return Ok(Redirect::to("/import").into_response());
    };
    let mapping = read_mapping(&f, table.rows[0].len());
    let report = run(&st, &me, &table, &mapping, false).await?;
    if let Some(p) = token_path(&st, token) {
        let _ = tokio::fs::remove_file(p).await;
    }
    db::audit::record(
        &st.pool,
        &me.actor(),
        "asset.import",
        "asset",
        None,
        serde_json::json!({ "created": report.created, "updated": report.updated, "issued": report.issued, "errors": report.errors.len() }),
    )
    .await?;
    let args = [
        ("created", report.created.to_string()),
        ("updated", report.updated.to_string()),
        ("errors", report.errors.len().to_string()),
    ];
    Ok(crate::web::flash(
        Redirect::to("/assets"),
        "ok",
        "import.done",
        &args,
    ))
}

// ---------- export ----------

/// CSV-injectie: een cel die met = + - @ (of tab/CR) begint wordt door Excel als formule uitgevoerd.
fn safe_cell(s: &str) -> String {
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_string()
    }
}

/// UTF-8 met BOM en `;` als scheidingsteken: opent in NL/DE-Excel direct in kolommen en met juiste tekens.
/// ponytail: wie een Engelse Excel gebruikt kiest bij openen het scheidingsteken; geen instelling in v1.
fn csv_bytes(header: &[&str], rows: &[Vec<String>]) -> Vec<u8> {
    let mut w = csv::WriterBuilder::new()
        .delimiter(b';')
        .from_writer(b"\xEF\xBB\xBF".to_vec());
    let _ = w.write_record(header);
    for r in rows {
        let _ = w.write_record(r.iter().map(|c| safe_cell(c)));
    }
    w.into_inner().unwrap_or_default()
}

fn csv_response(name: &str, body: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

#[derive(Deserialize)]
struct AssetsQ {
    q: Option<String>,
    asset_type_id: Option<String>,
    status: Option<String>,
}

fn status_name(s: AssetStatus) -> &'static str {
    match s {
        AssetStatus::Available => "available",
        AssetStatus::Issued => "issued",
        AssetStatus::Defective => "defective",
        AssetStatus::Retired => "retired",
        AssetStatus::Lost => "lost",
    }
}

/// Kolomnamen = de importkoppen, zodat een export weer te importeren is.
async fn assets_csv(
    State(st): State<AppState>,
    me: Me,
    Query(p): Query<AssetsQ>,
) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let status = match p.status.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => Some(
            serde_json::from_value::<AssetStatus>(serde_json::json!(s))
                .map_err(|_| AppError::Invalid("error.invalid".into()))?,
        ),
        None => None,
    };
    let filter = AssetFilter {
        q: p.q.map(|q| q.trim().to_string()).filter(|q| !q.is_empty()),
        asset_type_id: p.asset_type_id.and_then(|s| s.parse().ok()),
        status,
        missing_tag: false,
        limit: 0,
        offset: 0,
    };
    let (assets, _) = db::assets::list(&st.pool, &filter).await?;
    let rows: Vec<Vec<String>> = assets
        .iter()
        .map(|a| {
            vec![
                a.type_name.clone(),
                a.brand.clone(),
                a.model.clone(),
                a.serial_number.clone().unwrap_or_default(),
                a.imei.clone().unwrap_or_default(),
                a.asset_tag.clone().unwrap_or_default(),
                a.purchase_date.clone().unwrap_or_default(),
                status_name(a.status).into(),
                a.notes.clone(),
                a.holder_name.clone().unwrap_or_default(),
            ]
        })
        .collect();
    db::audit::record(
        &st.pool,
        &me.actor(),
        "export.assets",
        "asset",
        None,
        serde_json::json!({ "rows": rows.len() }),
    )
    .await?;
    Ok(csv_response(
        "assets.csv",
        csv_bytes(&TARGETS_EXPORT, &rows),
    ))
}
const TARGETS_EXPORT: [&str; 10] = [
    "type",
    "brand",
    "model",
    "serial_number",
    "imei",
    "asset_tag",
    "purchase_date",
    "status",
    "notes",
    "holder",
];

#[derive(Deserialize)]
struct HistoryQ {
    asset_id: Option<String>,
    employee_id: Option<String>,
}

/// Historie van één asset (`?asset_id=`), één medewerker (`?employee_id=`) of alle assets.
async fn history_csv(
    State(st): State<AppState>,
    me: Me,
    Query(p): Query<HistoryQ>,
) -> Result<Response, AppError> {
    me.require(Role::Readonly)?;
    let id = |s: &Option<String>| s.as_deref().and_then(|s| s.trim().parse::<i64>().ok());
    let mut hist = if let Some(a) = id(&p.asset_id) {
        db::assets::history(&st.pool, a).await?
    } else if let Some(e) = id(&p.employee_id) {
        db::issues::employee_history(&st.pool, e).await?
    } else {
        // ponytail: één query per asset; prima voor honderden/enkele duizenden assets op lokale SQLite.
        let (assets, _) = db::assets::list(&st.pool, &AssetFilter::default()).await?;
        let mut all = vec![];
        for a in assets {
            all.extend(db::assets::history(&st.pool, a.id).await?);
        }
        all
    };
    hist.sort_by(|a, b| b.at.cmp(&a.at));
    let rows: Vec<Vec<String>> = hist
        .iter()
        .map(|h| {
            vec![
                h.at.clone(),
                h.kind.clone(),
                h.reference.clone(),
                h.employee_name.clone(),
                h.asset_label.clone(),
                h.condition.clone(),
                h.note.clone(),
                h.by_name.clone(),
            ]
        })
        .collect();
    db::audit::record(
        &st.pool,
        &me.actor(),
        "export.history",
        "asset",
        None,
        serde_json::json!({ "rows": rows.len() }),
    )
    .await?;
    let head = [
        "at",
        "kind",
        "reference",
        "employee",
        "asset",
        "condition",
        "note",
        "by",
    ];
    Ok(csv_response("history.csv", csv_bytes(&head, &rows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/").to_string() + name)
            .expect(name)
    }

    #[test]
    fn dates() {
        for (i, o) in [
            ("2026-11-22", "2026-11-22"),
            ("22-11-2026", "2026-11-22"),
            ("2/3/2025", "2025-03-02"), // dag-eerst
            ("22.11.26", "2026-11-22"),
            ("2026-11-22T10:15:00Z", "2026-11-22"),
            ("45000", "2023-03-15"), // Excel-serienummer
            ("", ""),
        ] {
            assert_eq!(norm_date(i), Ok(o.to_string()), "{i}");
        }
        for bad in ["31-02-2025", "13/13/2025", "gisteren", "2025-1", "1-1-1900"] {
            assert!(norm_date(bad).is_err(), "{bad}");
        }
        assert_eq!(norm_date("29-02-2024").unwrap(), "2024-02-29");
        assert!(norm_date("29-02-2023").is_err());
    }

    #[test]
    fn statuses() {
        assert_eq!(norm_status("Beschikbaar"), Ok("available".into()));
        assert_eq!(norm_status("In gebruik"), Ok("issued".into()));
        assert_eq!(norm_status("Defekt"), Ok("defective".into()));
        assert_eq!(norm_status(""), Ok(String::new()));
        assert!(norm_status("???").is_err());
    }

    #[test]
    fn csv_semicolon_bom_and_latin1() {
        let t = read_table(
            b"\xEF\xBB\xBFSoort;Merk;Serienummer\nLaptop;Dell;\"A;1\"\n\n;;\nTelefoon;Apple;B2\n",
        )
        .unwrap();
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.rows[1], ["Laptop", "Dell", "A;1"]);
        let t = read_table(b"type,merk\nHeadset,Jabra \xE9\n").unwrap(); // 0xE9 = é in Latin-1
        assert_eq!(t.rows[1][1], "Jabra é");
        assert_eq!(read_table(b"alleen kopregel\n"), Err(ParseError::Empty));
        assert_eq!(read_table(b"a\0b\n1\n2\n"), Err(ParseError::Unreadable));
    }

    #[test]
    fn detect_headers_nl_en_de() {
        let h: Vec<String> = [
            "Soort",
            "Merk",
            "Model",
            "Serienummer",
            "IMEI",
            "Inventarisnummer",
            "Aankoopdatum",
            "Status",
            "Opmerking",
            "Medewerker",
            "Kleur",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let m = detect(&h);
        assert_eq!(m.len(), 10);
        assert_eq!(
            (
                m["type_name"],
                m["serial_number"],
                m["asset_tag"],
                m["holder"]
            ),
            (0, 3, 5, 9)
        );
        let h: Vec<String> = ["Typ", "Hersteller", "Seriennummer"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(detect(&h).len(), 3);
    }

    /// Het rommelige voorbeeldbestand (app/testdata/assets-messy.csv): kolommen worden herkend, slechte regels
    /// komen per regelnummer in het rapport en gaan niet naar de db.
    #[test]
    fn messy_csv_fixture() {
        let t = read_table(&fixture("assets-messy.csv")).unwrap();
        let m: BTreeMap<String, usize> = detect(&t.rows[0])
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (rows, errors) = build_rows(&t, &m);
        assert!(rows.len() >= 4, "{rows:?}");
        assert!(
            errors.iter().any(|e| e.1 == "import.err_date")
                && errors.iter().any(|e| e.1 == "import.err_status"),
            "{errors:?}"
        );
        let laptop = rows.iter().find(|r| r.serial_number == "SN-001").unwrap();
        assert_eq!(
            (laptop.purchase_date.as_str(), laptop.status.as_str()),
            ("2024-03-05", "")
        ); // leeg = beschikbaar (db)
        assert_eq!(
            rows.iter()
                .find(|r| r.serial_number == "SN-002")
                .unwrap()
                .status,
            "issued"
        );
        // regelnummers verwijzen naar het bronbestand (kopregel = 1)
        assert!(rows.iter().all(|r| r.line >= 2));
    }

    /// B-013: regelnummers zijn bestandsregels, ook na een lege regel of een regel met alleen scheidingstekens.
    #[test]
    fn line_numbers_survive_blank_lines() {
        let t = read_table(&fixture("assets-messy.csv")).unwrap();
        let m: BTreeMap<String, usize> = detect(&t.rows[0])
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (rows, errors) = build_rows(&t, &m);
        assert_eq!(errors.iter().map(|e| e.0).collect::<Vec<_>>(), [4, 5]); // 31-02 en onbekende status
        let line_of = |sn: &str| {
            rows.iter()
                .filter(|r| r.serial_number == sn)
                .map(|r| r.line)
                .collect::<Vec<_>>()
        };
        assert_eq!(line_of("SN-001"), [2, 8]); // tweede (dubbele) regel staat op bestandsregel 8
        // echte lege regel (de csv-crate slaat die over)
        let t = read_table(b"a;b\n1;x\n\n2;y\n").unwrap();
        assert_eq!(t.lines, [1, 2, 4]);
        // Excel: rijnummer, met een lege rij ertussen
        let t = read_table(&fixture("assets.xlsx")).unwrap();
        assert_eq!(t.lines, [1, 2, 3, 5]);
    }

    #[test]
    fn xlsx_fixture_numbers_and_dates() {
        let t = read_table(&fixture("assets.xlsx")).unwrap();
        let m: BTreeMap<String, usize> = detect(&t.rows[0])
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (rows, errors) = build_rows(&t, &m);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rows.len(), 3);
        // IMEI en serienummer als getal in Excel: geen ".0", geen wetenschappelijke notatie
        assert_eq!(rows[0].imei, "356938035643809");
        assert_eq!(rows[1].serial_number, "12345");
        assert_eq!(rows[0].purchase_date, "2024-03-05"); // echte datumcel
        assert_eq!(rows[1].purchase_date, "2023-12-31"); // tekstcel dag-eerst
    }

    #[test]
    fn mapping_form_is_validated() {
        let f = |k: &str, v: &str| (k.to_string(), v.to_string());
        let m = read_mapping(
            &[
                f("map_brand", "1"),
                f("map_model", ""),
                f("map_imei", "99"),
                f("map_evil", "0"),
                f("token", "x"),
            ],
            3,
        );
        assert_eq!(m, BTreeMap::from([("brand".to_string(), 1)]));
    }

    #[test]
    fn token_is_hex_only() {
        assert!(token_ok("0123456789abcdef0123456789ABCDEF"));
        for bad in [
            "../../etc/passwd",
            "",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert!(!token_ok(bad), "{bad}");
        }
    }

    #[test]
    fn export_is_excel_safe() {
        assert_eq!(safe_cell("=1+1"), "'=1+1");
        assert_eq!(safe_cell("Dell"), "Dell");
        let b = csv_bytes(
            &["a", "b"],
            &[
                vec!["x;y".into(), "ä\"".into()],
                vec!["@cmd".into(), String::new()],
            ],
        );
        let s = String::from_utf8(b).unwrap();
        assert!(s.starts_with('\u{feff}'));
        assert!(
            s.contains("\"x;y\";\"ä\"\"\"") && s.contains("'@cmd;"),
            "{s}"
        );
    }
}
