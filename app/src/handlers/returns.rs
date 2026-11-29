//! Eigenaar: BE3. Inname-flow: medewerker → items + conditie → bewijs → tekenen of papier → PDF.
//! Zelfde volgorde als de uitgifte (SPEC §8.3 slot): PDF → één transactie → bij fout PDF wissen.
use super::documents::support::*;
use crate::web::{AppError, AppState, Issuer, Reader, flash, hx_redirect, is_partial, redirect};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::{
    documents::{AgreementKind, DocStatus, NewDocument},
    issues::{Condition, IssueItem, NewReturn, NewReturnItem},
};
use serde_json::json;
use std::{collections::HashMap, time::Instant};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/return/new", get(start))
        .route("/return/scan", post(scan))
        .route("/return/review", post(review))
        .route("/return", post(finish))
        .route("/returns/{id}", get(detail))
}

const CONDITIONS: [&str; 4] = ["good", "damaged", "defective", "missing"];

/// `/return/new` (zoeken) of `/return/new?employee_id=&select=` (items van een medewerker). `select` mag herhaald of komma-gescheiden.
async fn start(
    State(st): State<AppState>,
    _me: Issuer,
    Query(q): Query<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let emp_id = q
        .iter()
        .find(|(k, _)| k == "employee_id")
        .and_then(|(_, v)| v.parse::<i64>().ok());
    let Some(emp_id) = emp_id else {
        let ctx = json!({ "q": q.iter().find(|(k, _)| k == "q").map(|(_, v)| v.as_str()).unwrap_or(""), "nav": "return" });
        return Ok(st
            .render("pages/return/start.html", jv(&ctx))?
            .into_response());
    };
    let employee = db::employees::get(&st.pool, emp_id).await?; // ook uit dienst: die leveren in
    let selected: Vec<i64> = q
        .iter()
        .filter(|(k, _)| k == "select")
        .flat_map(|(_, v)| v.split(','))
        .filter_map(|v| v.trim().parse().ok())
        .collect();
    let open = db::issues::open_items(&st.pool, emp_id).await?;
    let ctx = json!({ "employee": employee, "open_items": open, "selected": selected, "conditions": CONDITIONS, "errors": {}, "nav": "return" });
    Ok(st
        .render("pages/return/items.html", jv(&ctx))?
        .into_response())
}

/// Alleen `code`. Succes: de browser gaat naar de itemlijst van de houder met dit item aangevinkt.
async fn scan(
    State(st): State<AppState>,
    me: Issuer,
    headers: HeaderMap,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let lang = ui_lang(&st, &me.user).await;
    let code = f.get("code").map(|c| c.trim()).unwrap_or_default();
    let fail = |m: String| -> Result<Response, AppError> {
        if is_partial(&headers) {
            Ok(st
                .render(
                    "pages/return/_scan_error.html",
                    jv(&json!({ "message": m })),
                )?
                .into_response())
        } else {
            Ok(redirect("/return/new"))
        }
    };
    if code.is_empty() || code.chars().count() > 128 {
        return fail(st.t(
            &lang,
            "error.not_found",
            &[("code", code.chars().take(128).collect())],
        ));
    }
    let Some(asset) = db::assets::find_by_code(&st.pool, code).await? else {
        return fail(st.t(&lang, "error.not_found", &[("code", code.to_string())]));
    };
    let Some(holder) = asset.holder_employee_id else {
        return fail(st.t(&lang, "error.not_issued", &[("code", code.to_string())]));
    };
    let item = db::issues::open_items(&st.pool, holder)
        .await?
        .into_iter()
        .find(|i| i.asset_id == asset.id);
    let Some(item) = item else {
        return fail(st.t(&lang, "error.not_issued", &[("code", code.to_string())]));
    };
    let to = format!("/return/new?employee_id={holder}&select={}", item.id);
    Ok(if is_partial(&headers) {
        hx_redirect(&to)
    } else {
        redirect(&to)
    })
}

struct ReturnForm {
    employee_id: i64,
    item_ids: Vec<i64>,
    cond: HashMap<i64, String>,
    note: HashMap<i64, String>,
    doc_lang: Option<String>,
    mode: String,
    signature: String,
    agreement_id: Option<i64>,
}
impl ReturnForm {
    fn parse(f: Vec<(String, String)>) -> Self {
        let mut s = Self {
            employee_id: 0,
            item_ids: vec![],
            cond: HashMap::new(),
            note: HashMap::new(),
            doc_lang: None,
            mode: String::new(),
            signature: String::new(),
            agreement_id: None,
        };
        for (k, v) in f {
            match k.as_str() {
                "employee_id" => s.employee_id = v.parse().unwrap_or(0),
                "issue_item_ids" => {
                    if let Ok(id) = v.parse::<i64>()
                        && !s.item_ids.contains(&id)
                    {
                        s.item_ids.push(id);
                    }
                }
                "doc_lang" => s.doc_lang = Some(v),
                "mode" => s.mode = v,
                "signature" => s.signature = v,
                "agreement_id" => s.agreement_id = v.parse().ok(),
                _ => {
                    if let Some(id) = k.strip_prefix("condition_").and_then(|i| i.parse().ok()) {
                        s.cond.insert(id, v);
                    } else if let Some(id) = k.strip_prefix("note_").and_then(|i| i.parse().ok()) {
                        s.note.insert(id, v.chars().take(500).collect());
                    }
                }
            }
        }
        s
    }
}

struct Line {
    item: IssueItem,
    condition: Condition,
    note: String,
}

/// De gekozen items; elk moet openstaand zijn bij deze medewerker.
async fn load_lines(f: &ReturnForm, open: &[IssueItem]) -> Result<Vec<Line>, AppError> {
    let mut out = Vec::new();
    for id in &f.item_ids {
        let item = open
            .iter()
            .find(|i| i.id == *id)
            .cloned()
            .ok_or_else(|| AppError::Conflict("error.already_returned".into()))?;
        let condition = parse_cond(f.cond.get(id).map(String::as_str).unwrap_or("good"), true)
            .ok_or_else(|| AppError::Invalid("error.invalid".into()))?;
        out.push(Line {
            item,
            condition,
            note: f.note.get(id).cloned().unwrap_or_default(),
        });
    }
    Ok(out)
}

async fn doc_items(st: &AppState, lang: &str, lines: &[Line]) -> Vec<docs::DocItem> {
    let mut out = Vec::new();
    for l in lines {
        {
            let i = &l.item;
            let mut d = doc_item(
                st,
                lang,
                i.type_builtin_key.as_deref(),
                &i.type_name,
                &i.brand,
                &i.model,
                i.serial_number.as_deref(),
                i.asset_tag.as_deref(),
                l.condition,
                &l.note,
            );
            d.extra = extra_line(st, lang, i.asset_id).await;
            out.push(d);
        }
    }
    out
}

async fn agreement(
    st: &AppState,
    lang: &str,
) -> Result<db::documents::AgreementTemplate, AppError> {
    Ok(db::documents::active_agreement(&st.pool, AgreementKind::Return, lang).await?)
}

async fn items_page(
    st: &AppState,
    status: StatusCode,
    employee: &db::employees::Employee,
    open: Vec<IssueItem>,
    selected: &[i64],
    errors: serde_json::Value,
) -> Result<Response, AppError> {
    let ctx = json!({ "employee": employee, "open_items": open, "selected": selected, "conditions": CONDITIONS, "errors": errors, "nav": "return" });
    Ok((status, st.render("pages/return/items.html", jv(&ctx))?).into_response())
}

async fn review_page(
    st: &AppState,
    me: &Issuer,
    status: StatusCode,
    f: &ReturnForm,
    lines: &[Line],
    employee: &db::employees::Employee,
    errors: serde_json::Value,
) -> Result<Response, AppError> {
    let lang = doc_lang(st, f.doc_lang.as_deref(), employee).await;
    let agr = agreement(st, &lang).await?;
    let vals = values(st, &lang, employee, &issuer_name(&me.user), "…").await?;
    let html = docs::preview_html(
        &agr.body,
        &vals,
        &doc_items(st, &lang, lines).await,
        &st.i18n.section(&lang, "pdf."),
    )?;
    let printer = db::settings::get(&st.pool, "print.printer")
        .await?
        .unwrap_or_default();
    let items: Vec<_> = lines
        .iter()
        .map(|l| json!({ "item": l.item, "condition": cond_str(l.condition), "note": l.note }))
        .collect();
    let ctx = json!({
        "employee": employee, "items": items, "doc_lang": lang, "agreement": agr, "agreement_html": html,
        "printer_set": !printer.trim().is_empty(), "errors": errors, "nav": "return",
    });
    Ok((status, st.render("pages/return/review.html", jv(&ctx))?).into_response())
}

async fn review(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let f = ReturnForm::parse(f);
    let employee = db::employees::get(&st.pool, f.employee_id).await?;
    let open = db::issues::open_items(&st.pool, employee.id).await?;
    if f.item_ids.is_empty() {
        return items_page(
            &st,
            StatusCode::UNPROCESSABLE_ENTITY,
            &employee,
            open,
            &[],
            json!({ "issue_item_ids": "error.required" }),
        )
        .await;
    }
    let lines = load_lines(&f, &open).await?;
    review_page(&st, &me, StatusCode::OK, &f, &lines, &employee, json!({})).await
}

/// Zelfde inname net al gedaan (dubbelklik, terug-knop)? Dan: ga naar die inname.
async fn same_recent_return(st: &AppState, employee_id: i64, item_ids: &[i64]) -> Option<i64> {
    let mut want = item_ids.to_vec();
    want.sort();
    for r in db::issues::recent_returns(&st.pool, 20).await.ok()? {
        if r.employee_id == employee_id && is_recent(&r.returned_at) {
            let (_, items) = db::issues::get_return(&st.pool, r.id).await.ok()?;
            let mut have: Vec<i64> = items.iter().map(|x| x.issue_item_id).collect();
            have.sort();
            if have == want {
                return Some(r.id);
            }
        }
    }
    None
}

async fn finish(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let t0 = Instant::now();
    let f = ReturnForm::parse(f);
    let lang_ui = ui_lang(&st, &me.user).await;
    let employee = db::employees::get(&st.pool, f.employee_id).await?;
    let screen = match f.mode.as_str() {
        "screen" => true,
        "paper" => false,
        _ => return Err(AppError::Invalid("error.invalid".into())),
    };
    let open = db::issues::open_items(&st.pool, employee.id).await?;
    if f.item_ids.is_empty() {
        return items_page(
            &st,
            StatusCode::UNPROCESSABLE_ENTITY,
            &employee,
            open,
            &[],
            json!({ "issue_item_ids": "error.required" }),
        )
        .await;
    }
    let lines = match load_lines(&f, &open).await {
        Ok(l) => l,
        Err(AppError::Conflict(_)) => {
            if let Some(id) = same_recent_return(&st, employee.id, &f.item_ids).await {
                return Ok(redirect(&format!("/returns/{id}")));
            }
            let msg = st.t(&lang_ui, "error.already_returned", &[]);
            return items_page(
                &st,
                StatusCode::CONFLICT,
                &employee,
                open,
                &[],
                json!({ "_form": msg }),
            )
            .await;
        }
        Err(e) => return Err(e),
    };
    let signature = if screen {
        match decode_signature(&f.signature) {
            Ok(png) => Some(png),
            Err(key) => {
                return review_page(
                    &st,
                    &me,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &f,
                    &lines,
                    &employee,
                    json!({ "signature": key }),
                )
                .await;
            }
        }
    } else {
        None
    };

    let lang = doc_lang(&st, f.doc_lang.as_deref(), &employee).await;
    let reference = db::new_reference('R');
    let agr = agreement(&st, &lang).await?;
    // De getekende tekst moet de tekst op het scherm zijn: is de actieve versie intussen gewijzigd, opnieuw reviewen.
    if f.agreement_id.is_some_and(|id| id != agr.id) {
        let msg = st.t(&lang_ui, "error.agreement_changed", &[]);
        return review_page(
            &st,
            &me,
            StatusCode::CONFLICT,
            &f,
            &lines,
            &employee,
            json!({ "_form": msg }),
        )
        .await;
    }
    let vals = values(&st, &lang, &employee, &issuer_name(&me.user), &reference).await?;
    let job = DocJob::new(
        &st,
        &lang,
        agr.body.clone(),
        vals,
        doc_items(&st, &lang, &lines).await,
        signature,
    )
    .await?;
    let stored = render_and_store(&st, job, &reference).await?;

    let new = NewReturn {
        reference: reference.clone(),
        employee_id: employee.id,
        items: lines
            .iter()
            .map(|l| NewReturnItem {
                issue_item_id: l.item.id,
                condition: l.condition,
                note: l.note.clone(),
            })
            .collect(),
        lang: lang.clone(),
        agreement_template_id: agr.id,
        note: String::new(),
        document: NewDocument {
            file_path: stored.rel.clone(),
            sha256: stored.sha256.clone(),
            status: if screen {
                DocStatus::SignedScreen
            } else {
                DocStatus::Pending
            },
        },
    };
    let ret_id = match db::issues::create_return(&st.pool, &me.actor(), &new).await {
        Ok(id) => id,
        Err(e) => {
            let _ = tokio::fs::remove_file(&stored.abs).await;
            if matches!(e, db::Error::Conflict(_)) {
                if let Some(id) = same_recent_return(&st, employee.id, &f.item_ids).await {
                    return Ok(redirect(&format!("/returns/{id}")));
                }
                let open = db::issues::open_items(&st.pool, employee.id).await?;
                let msg = st.t(&lang_ui, "error.already_returned", &[]);
                return items_page(
                    &st,
                    StatusCode::CONFLICT,
                    &employee,
                    open,
                    &[],
                    json!({ "_form": msg }),
                )
                .await;
            }
            return Err(e.into());
        }
    };
    tracing::info!(ret = %reference, items = lines.len(), pdf_ms = stored.render_ms as u64, total_ms = t0.elapsed().as_millis() as u64, "inname afgerond");

    let to = format!("/returns/{ret_id}");
    if screen {
        return Ok(redirect(&to));
    }
    let (ret, _) = db::issues::get_return(&st.pool, ret_id).await?;
    let doc_id = ret
        .document_id
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("document ontbreekt")))?;
    Ok(
        match print_file(&st, &me.actor(), doc_id, stored.abs).await {
            Ok(()) => flash(redirect(&to), "ok", "documents.print_ok", &[]),
            Err(_) => flash(redirect(&to), "warn", "error.printer", &[]),
        },
    )
}

async fn detail(
    State(st): State<AppState>,
    _me: Reader,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let (ret, items) = db::issues::get_return(&st.pool, id).await?;
    let document = match ret.document_id {
        Some(d) => Some(db::documents::get(&st.pool, d).await?),
        None => None,
    };
    let employee = db::employees::get(&st.pool, ret.employee_id).await?;
    let ctx = json!({ "ret": ret, "items": items, "document": document, "employee": employee, "nav": "return" });
    Ok(st
        .render("pages/return/detail.html", jv(&ctx))?
        .into_response())
}
