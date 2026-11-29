//! Eigenaar: BE3. Instellingen: briefpapier, overeenkomsten, printer.
use super::documents::support::*;
use crate::web::{Admin, AppError, AppState, flash, redirect};
use axum::{
    Form, Router,
    extract::{Multipart, Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::documents::{AgreementKind, LetterheadKind};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/settings/letterhead",
            get(letterhead).post(upload_letterhead),
        )
        .route("/settings/letterhead/preview.pdf", get(letterhead_preview))
        .route("/settings/letterhead/{kind}/pdf", get(letterhead_file))
        .route(
            "/settings/letterhead/{kind}/delete",
            post(delete_letterhead),
        )
        .route("/settings/agreements", get(agreements).post(agreement_save))
        .route("/settings/agreements/new", get(agreement_new))
        .route("/settings/agreements/{id}", get(agreement_show))
        .route(
            "/settings/agreements/{id}/activate",
            post(agreement_activate),
        )
        .route(
            "/settings/agreements/{id}/preview.pdf",
            get(agreement_preview),
        )
        .route("/settings/printer", get(printer).post(save_printer))
        .route("/settings/printer/test", post(print_test))
}

fn kind_of(s: &str) -> Option<LetterheadKind> {
    match s {
        "first" => Some(LetterheadKind::First),
        "continuation" => Some(LetterheadKind::Continuation),
        _ => None,
    }
}

fn pdf_inline(bytes: Vec<u8>, name: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("inline; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        bytes,
    )
        .into_response()
}

// ---------- briefpapier ----------

async fn letterhead_page(
    st: &AppState,
    status: StatusCode,
    errors: serde_json::Value,
) -> Result<Response, AppError> {
    let all = db::documents::letterheads(&st.pool).await?;
    let find = |k| all.iter().find(|l| l.kind == k).cloned();
    let ctx = json!({ "first": find(LetterheadKind::First), "continuation": find(LetterheadKind::Continuation), "errors": errors, "nav": "settings" });
    Ok((
        status,
        st.render("pages/settings/letterhead.html", jv(&ctx))?,
    )
        .into_response())
}

async fn letterhead(State(st): State<AppState>, _me: Admin) -> Result<Response, AppError> {
    letterhead_page(&st, StatusCode::OK, json!({})).await
}

async fn upload_letterhead(
    State(st): State<AppState>,
    me: Admin,
    mut mp: Multipart,
) -> Result<Response, AppError> {
    let (mut kind, mut data) = (String::new(), None::<Vec<u8>>);
    while let Some(field) = mp
        .next_field()
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    {
        match field.name() {
            Some("kind") => kind = field.text().await.unwrap_or_default(),
            Some("file") => {
                data = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|_| AppError::Invalid("error.upload_too_large".into()))?
                        .to_vec(),
                )
            }
            _ => {}
        }
    }
    let k = kind_of(&kind).ok_or_else(|| AppError::Invalid("error.invalid".into()))?;
    let Some(bytes) = data.filter(|b| !b.is_empty()) else {
        return letterhead_page_err(&st, &kind, "error.required").await;
    };
    if bytes.len() > st.cfg.server.max_upload_mb.max(1) * 1024 * 1024 {
        return letterhead_page_err(&st, &kind, "error.upload_too_large").await;
    }
    if !bytes.starts_with(b"%PDF-") {
        return letterhead_page_err(&st, &kind, "error.upload_type").await;
    }
    // Eerst in tmp controleren (qpdf --check, 1 pagina), dan pas definitief.
    let sha = docs::sha256_hex(&bytes);
    let tmp = st
        .cfg
        .paths
        .data_dir
        .join("tmp")
        .join(format!("lh-{}.pdf", &sha[..16]));
    let (t2, b2) = (tmp.clone(), bytes.clone());
    tokio::task::spawn_blocking(move || docs::write_atomic(&t2, &b2))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(|e| AppError::Internal(e.into()))?;
    let qpdf = qpdf_path(&st);
    let t3 = tmp.clone();
    let check = tokio::task::spawn_blocking(move || docs::check_letterhead(&t3, &qpdf))
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    let _ = tokio::fs::remove_file(&tmp).await;
    if let Err(e) = check {
        let m = e.to_string();
        return letterhead_page_err(
            &st,
            &kind,
            if m == "error.letterhead_pages" {
                "error.letterhead_pages"
            } else {
                "error.letterhead_invalid"
            },
        )
        .await;
    }
    let rel = format!("letterhead/{kind}-{}.pdf", &sha[..8]);
    let abs = data_path(&st, &rel)?;
    let a2 = abs.clone();
    tokio::task::spawn_blocking(move || docs::write_atomic(&a2, &bytes))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(|e| AppError::Internal(e.into()))?;
    let old = match db::documents::set_letterhead(&st.pool, &me.actor(), k, &rel, &sha).await {
        Ok(o) => o,
        Err(e) => {
            let _ = tokio::fs::remove_file(&abs).await;
            return Err(e.into());
        }
    };
    if let Some(old) = old.filter(|o| *o != rel)
        && let Ok(p) = data_path(&st, &old)
    {
        let _ = tokio::fs::remove_file(p).await; // na commit (SPEC §9.1)
    }
    Ok(redirect("/settings/letterhead"))
}

async fn letterhead_page_err(st: &AppState, kind: &str, key: &str) -> Result<Response, AppError> {
    letterhead_page(st, StatusCode::UNPROCESSABLE_ENTITY, json!({ kind: key })).await
}

async fn letterhead_file(
    State(st): State<AppState>,
    _me: Admin,
    Path(kind): Path<String>,
) -> Result<Response, AppError> {
    let k = kind_of(&kind).ok_or(AppError::NotFound)?;
    let l = db::documents::letterheads(&st.pool)
        .await?
        .into_iter()
        .find(|l| l.kind == k)
        .ok_or(AppError::NotFound)?;
    let bytes = tokio::fs::read(data_path(&st, &l.file_path)?)
        .await
        .map_err(|_| AppError::NotFound)?;
    Ok(pdf_inline(bytes, &format!("{kind}.pdf")))
}

async fn delete_letterhead(
    State(st): State<AppState>,
    me: Admin,
    Path(kind): Path<String>,
) -> Result<Response, AppError> {
    let k = kind_of(&kind).ok_or(AppError::NotFound)?;
    if let Some(old) = db::documents::remove_letterhead(&st.pool, &me.actor(), k).await? {
        let _ = tokio::fs::remove_file(data_path(&st, &old)?).await;
    }
    Ok(redirect("/settings/letterhead"))
}

// ---------- voorbeelddocumenten ----------

/// Voorbeelddata voor previews: één medewerker en een paar items.
async fn sample(
    st: &AppState,
    lang: &str,
    me: &db::users::User,
) -> Result<(BTreeMap<String, String>, Vec<docs::DocItem>), AppError> {
    let emp = db::employees::Employee {
        id: 0,
        source: db::employees::Source::Manual,
        external_id: None,
        employee_number: Some("E-1001".into()),
        name: "Alex Voorbeeld".into(),
        email: None,
        department: Some("Operations".into()),
        preferred_lang: None,
        enabled: true,
        removed_at: None,
        last_seen_at: None,
        open_items: 0,
    };
    let mut vals = values_unchecked(st, lang, &emp, &issuer_name(me), "I-EXAMPLE").await?;
    // Voorbeeld mag zonder bedrijfsnaam (B-007 geldt voor echte documenten).
    if vals["company_name"].trim().is_empty() {
        vals.insert("company_name".into(), "Example Company".into());
    }
    let it = |t: &str, b: &str, s: &str, tag: &str| docs::DocItem {
        type_name: t.into(),
        brand_model: b.into(),
        serial_number: s.into(),
        asset_tag: tag.into(),
        condition: st.i18n.t(lang, "condition.good", &[]),
        note: String::new(),
        extra: String::new(),
    };
    Ok((
        vals,
        vec![
            it("Laptop", "Example Book 14", "SN-EXAMPLE-0001", "T00001"),
            it("Phone", "Example Phone 5", "SN-EXAMPLE-0002", "T00002"),
            it("Headset", "Example Buds", "SN-EXAMPLE-0003", "T00003"),
        ],
    ))
}

async fn render_sample(
    st: &AppState,
    me: &db::users::User,
    lang: &str,
    template: String,
) -> Result<Vec<u8>, AppError> {
    let (vals, items) = sample(st, lang, me).await?;
    let job = DocJob::new(st, lang, template, vals, items, None).await?;
    Ok(job.render().await?.pdf)
}

/// Twee pagina's voorbeeld met het huidige briefpapier en vervolgpapier.
async fn letterhead_preview(State(st): State<AppState>, me: Admin) -> Result<Response, AppError> {
    let lang = ui_lang(&st, &me.user).await;
    let filler = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. ";
    let mut tpl = String::from("# Example\n\n{{items_table}}\n\n");
    for i in 1..=7 {
        tpl.push_str(&format!(
            "## {i}. {{{{company_name}}}}\n\n{}\n\n",
            filler.repeat(5)
        ));
    }
    tpl.push_str("{{employee_signature}}\n");
    Ok(pdf_inline(
        render_sample(&st, &me.user, &lang, tpl).await?,
        "preview.pdf",
    ))
}

// ---------- overeenkomsten ----------

fn lang_ok(st: &AppState, l: &str) -> bool {
    st.i18n.has_lang(l)
}

fn kind_s(s: &str) -> Option<AgreementKind> {
    match s {
        "issue" => Some(AgreementKind::Issue),
        "return" => Some(AgreementKind::Return),
        _ => None,
    }
}

async fn agreements(State(st): State<AppState>, _me: Admin) -> Result<Response, AppError> {
    let ctx =
        json!({ "agreements": db::documents::list_agreements(&st.pool).await?, "nav": "settings" });
    Ok(st
        .render("pages/settings/agreements.html", jv(&ctx))?
        .into_response())
}

fn form_ctx(
    kind: &str,
    lang: &str,
    name: &str,
    body: &str,
    agreement: Option<&db::documents::AgreementTemplate>,
    readonly: bool,
    errors: serde_json::Value,
) -> serde_json::Value {
    json!({
        "agreement": agreement, "kind": kind, "lang": lang, "name": name, "body": body,
        "placeholders": docs::known_placeholders(), "readonly": readonly, "errors": errors, "nav": "settings",
    })
}

async fn agreement_new(
    State(st): State<AppState>,
    _me: Admin,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let kind = q.get("kind").map(String::as_str).unwrap_or("issue");
    let lang = q.get("lang").map(String::as_str).unwrap_or("en");
    if kind_s(kind).is_none() || !lang_ok(&st, lang) {
        return Err(AppError::Invalid("error.invalid".into()));
    }
    let (mut name, mut body) = (String::new(), String::new());
    if let Some(id) = q.get("from").and_then(|f| f.parse::<i64>().ok()) {
        let a = db::documents::get_agreement(&st.pool, id).await?;
        (name, body) = (a.name, a.body);
    }
    let ctx = form_ctx(kind, lang, &name, &body, None, false, json!({}));
    Ok(st
        .render("pages/settings/agreement_form.html", jv(&ctx))?
        .into_response())
}

async fn agreement_show(
    State(st): State<AppState>,
    _me: Admin,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let a = db::documents::get_agreement(&st.pool, id).await?;
    let kind = if a.kind == AgreementKind::Issue {
        "issue"
    } else {
        "return"
    };
    let ctx = form_ctx(kind, &a.lang, &a.name, &a.body, Some(&a), true, json!({}));
    Ok(st
        .render("pages/settings/agreement_form.html", jv(&ctx))?
        .into_response())
}

async fn agreement_save(
    State(st): State<AppState>,
    me: Admin,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let g = |k: &str| f.get(k).cloned().unwrap_or_default();
    let (kind, lang, name, body) = (
        g("kind"),
        g("lang"),
        g("name").trim().to_string(),
        g("body").replace("\r\n", "\n"),
    );
    let k = kind_s(&kind).ok_or_else(|| AppError::Invalid("error.invalid".into()))?;
    if !lang_ok(&st, &lang) {
        return Err(AppError::Invalid("error.invalid".into()));
    }
    let ui = ui_lang(&st, &me.user).await;
    let mut errors = serde_json::Map::new();
    if name.is_empty() || name.chars().count() > 100 {
        errors.insert("name".into(), "error.required".into());
    }
    if body.trim().is_empty() || body.len() > 200_000 {
        errors.insert("body".into(), "error.required".into());
    } else {
        let unknown = docs::unknown_placeholders(&body);
        if !unknown.is_empty() {
            let list = unknown
                .iter()
                .map(|u| format!("{{{{{u}}}}}"))
                .collect::<Vec<_>>()
                .join(", ");
            errors.insert(
                "body".into(),
                st.t(&ui, "error.unknown_placeholder", &[("name", list)])
                    .into(),
            );
        } else {
            // Volledige proef (o.a. blokplaceholder midden in een regel) met voorbeelddata.
            let (vals, items) = sample(&st, &lang, &me.user).await?;
            if let Err(e) =
                docs::preview_html(&body, &vals, &items, &st.i18n.section(&lang, "pdf."))
            {
                errors.insert(
                    "body".into(),
                    st.t(&ui, "error.unknown_placeholder", &[("name", e.to_string())])
                        .into(),
                );
            }
        }
    }
    if !errors.is_empty() {
        let ctx = form_ctx(&kind, &lang, &name, &body, None, false, errors.into());
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            st.render("pages/settings/agreement_form.html", jv(&ctx))?,
        )
            .into_response());
    }
    db::documents::save_agreement(&st.pool, &me.actor(), k, &lang, &name, &body).await?;
    Ok(redirect("/settings/agreements"))
}

async fn agreement_activate(
    State(st): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    db::documents::activate_agreement(&st.pool, &me.actor(), id).await?;
    Ok(redirect("/settings/agreements"))
}

async fn agreement_preview(
    State(st): State<AppState>,
    me: Admin,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let a = db::documents::get_agreement(&st.pool, id).await?;
    Ok(pdf_inline(
        render_sample(&st, &me.user, &a.lang, a.body).await?,
        "preview.pdf",
    ))
}

// ---------- printer ----------

fn os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

async fn printer_page(
    st: &AppState,
    printer: String,
    result: Option<(bool, String)>,
    status: StatusCode,
) -> Result<Response, AppError> {
    let printers = tokio::task::spawn_blocking(docs::list_printers)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    // Keuzelijst van lokaal geïnstalleerde printers; een opgeslagen printer die (nu) niet bestaat blijft zichtbaar met een fout.
    let missing = !printer.is_empty() && !printers.contains(&printer);
    let mut options: Vec<[String; 2]> = printers.iter().map(|p| [p.clone(), p.clone()]).collect();
    if missing {
        options.push([printer.clone(), printer.clone()]);
    }
    let ctx = json!({
        "printer": printer, "os": os_name(), "options": options, "none_found": printers.is_empty(), "missing": missing, "nav": "settings",
        "result": result.map(|(ok, message)| json!({ "ok": ok, "message": message })),
    });
    Ok((status, st.render("pages/settings/printer.html", jv(&ctx))?).into_response())
}

async fn printer(State(st): State<AppState>, _me: Admin) -> Result<Response, AppError> {
    let p = db::settings::get(&st.pool, "print.printer")
        .await?
        .unwrap_or_default();
    printer_page(&st, p, None, StatusCode::OK).await
}

async fn save_printer(
    State(st): State<AppState>,
    me: Admin,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let p = f
        .get("printer")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if p.chars().count() > 127 || p.chars().any(char::is_control) {
        return Err(AppError::Invalid("error.invalid".into()));
    }
    db::settings::set_many(&st.pool, &me.actor(), &[("print.printer", p.as_str())]).await?;
    Ok(flash(
        redirect("/settings/printer"),
        "ok",
        "settings.saved",
        &[],
    ))
}

/// Testpagina naar de printer uit het formulier (of de opgeslagen). Fysiek printen gebeurt alleen op uitdrukkelijk verzoek van de beheerder.
async fn print_test(
    State(st): State<AppState>,
    me: Admin,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let lang = ui_lang(&st, &me.user).await;
    let printer = match f.get("printer") {
        Some(p) => p.trim().to_string(),
        None => db::settings::get(&st.pool, "print.printer")
            .await?
            .unwrap_or_default(),
    };
    let pdf = render_sample(
        &st,
        &me.user,
        &lang,
        "# Crovus\n\n{{company_name}} - {{location}}\n\n{{items_table}}\n".into(),
    )
    .await?;
    let abs = st
        .cfg
        .paths
        .data_dir
        .join("tmp")
        .join(format!("printtest-{}.pdf", &docs::sha256_hex(&pdf)[..12]));
    let (a, b) = (abs.clone(), pdf);
    tokio::task::spawn_blocking(move || docs::write_atomic(&a, &b))
        .await
        .map_err(|e| AppError::Internal(e.into()))?
        .map_err(|e| AppError::Internal(e.into()))?;
    let (a, p) = (abs.clone(), printer);
    let res = tokio::task::spawn_blocking(move || docs::print_pdf(&a, &p))
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    let _ = tokio::fs::remove_file(&abs).await;
    let ok = match &res {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "testprint mislukt");
            false
        }
    };
    let message = st.t(
        &lang,
        if ok {
            "documents.print_ok"
        } else {
            "error.printer"
        },
        &[],
    );
    let ctx = json!({ "ok": ok, "message": message });
    Ok(st
        .render("pages/documents/_print_result.html", jv(&ctx))?
        .into_response())
}
