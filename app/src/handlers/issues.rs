//! Eigenaar: BE3. Uitgifte-flow: medewerker → scannen → overeenkomst → tekenen of papier → PDF (SPEC §8.3).
use super::documents::support::*;
use crate::web::{AppError, AppState, Issuer, Reader, flash, redirect};
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::{
    assets::{Asset, AssetStatus},
    documents::{AgreementKind, DocStatus, NewDocument},
    issues::{Condition, NewIssue, NewIssueItem},
};
use serde_json::json;
use std::{collections::HashMap, time::Instant};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/issue/new", get(start))
        .route("/issue/items", get(items))
        .route("/issue/scan", post(scan))
        .route("/issue/review", post(review))
        .route("/issue", post(finish))
        .route("/issues/{id}", get(detail))
}

const CONDITIONS: [&str; 3] = ["good", "damaged", "defective"];

async fn start(
    State(st): State<AppState>,
    _me: Issuer,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let ctx = json!({ "q": q.get("q").cloned().unwrap_or_default(), "nav": "issue" });
    Ok(st
        .render("pages/issue/start.html", jv(&ctx))?
        .into_response())
}

/// Waarom een asset niet uitgegeven kan worden, vertaald. None = beschikbaar.
pub fn unavailable_msg(st: &AppState, lang: &str, a: &Asset) -> Option<String> {
    match a.status {
        AssetStatus::Available => None,
        AssetStatus::Issued => Some(st.t(
            lang,
            "error.already_issued",
            &[("name", a.holder_name.clone().unwrap_or_default())],
        )),
        s => {
            let key = serde_json::to_value(s)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            Some(st.t(
                lang,
                "error.not_available",
                &[("status", st.t(lang, &format!("asset_status.{key}"), &[]))],
            ))
        }
    }
}

async fn items(
    State(st): State<AppState>,
    _me: Issuer,
    Query(q): Query<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let emp_id: i64 = q
        .iter()
        .find(|(k, _)| k == "employee_id")
        .and_then(|(_, v)| v.parse().ok())
        .ok_or(AppError::NotFound)?;
    let employee = db::employees::get(&st.pool, emp_id).await?;
    if employee.is_gone() {
        return Err(AppError::Conflict("error.employee_gone".into()));
    }
    let mut assets = Vec::new();
    for (_, v) in q.iter().filter(|(k, _)| k == "asset_ids") {
        if let Ok(id) = v.parse::<i64>()
            && let Ok(a) = db::assets::get(&st.pool, id).await
        {
            assets.push(a);
        }
    }
    let ctx =
        json!({ "employee": employee, "items": assets, "conditions": CONDITIONS, "nav": "issue" });
    Ok(st
        .render("pages/issue/items.html", jv(&ctx))?
        .into_response())
}

/// `scan.js` stuurt alleen `code`; dubbele scans vangt de browser af.
async fn scan(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let lang = ui_lang(&st, &me.user).await;
    let code = f.get("code").map(|c| c.trim()).unwrap_or_default();
    let err = |message: String| -> Result<Response, AppError> {
        Ok(st
            .render(
                "pages/issue/_scan_error.html",
                jv(&json!({ "message": message })),
            )?
            .into_response())
    };
    if code.is_empty() || code.chars().count() > 128 {
        return err(st.t(
            &lang,
            "error.not_found",
            &[("code", code.chars().take(128).collect())],
        ));
    }
    let Some(asset) = db::assets::find_by_code(&st.pool, code).await? else {
        return err(st.t(&lang, "error.not_found", &[("code", code.to_string())]));
    };
    if let Some(m) = unavailable_msg(&st, &lang, &asset) {
        return err(m);
    }
    let ctx = json!({ "asset": asset, "conditions": CONDITIONS });
    Ok(st
        .render("pages/issue/_item_row.html", jv(&ctx))?
        .into_response())
}

/// Ingevulde formulier van review/finish.
struct IssueForm {
    employee_id: i64,
    asset_ids: Vec<i64>,
    cond: HashMap<i64, String>,
    note: HashMap<i64, String>,
    doc_lang: Option<String>,
    mode: String,
    signature: String,
    agreement_id: Option<i64>,
}
impl IssueForm {
    fn parse(f: Vec<(String, String)>) -> Self {
        let mut s = Self {
            employee_id: 0,
            asset_ids: vec![],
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
                "asset_ids" => {
                    if let Ok(id) = v.parse::<i64>()
                        && !s.asset_ids.contains(&id)
                    {
                        s.asset_ids.push(id);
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
    asset: Asset,
    condition: Condition,
    note: String,
}

async fn load_lines(st: &AppState, f: &IssueForm) -> Result<Vec<Line>, AppError> {
    let mut out = Vec::new();
    for id in &f.asset_ids {
        let asset = db::assets::get(&st.pool, *id).await?;
        let condition = parse_cond(f.cond.get(id).map(String::as_str).unwrap_or("good"), false)
            .ok_or_else(|| AppError::Invalid("error.invalid".into()))?;
        out.push(Line {
            asset,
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
            let a = &l.asset;
            let mut d = doc_item(
                st,
                lang,
                a.type_builtin_key.as_deref(),
                &a.type_name,
                &a.brand,
                &a.model,
                a.serial_number.as_deref(),
                a.asset_tag.as_deref(),
                l.condition,
                &l.note,
            );
            d.extra = extra_line(st, lang, a.id).await;
            out.push(d);
        }
    }
    out
}

async fn agreement(
    st: &AppState,
    lang: &str,
) -> Result<db::documents::AgreementTemplate, AppError> {
    Ok(db::documents::active_agreement(&st.pool, AgreementKind::Issue, lang).await?)
}

/// Reviewscherm (voorbeeld + handtekening). `form_error`: vooraf vertaalde melding.
async fn review_page(
    st: &AppState,
    me: &Issuer,
    status: StatusCode,
    f: &IssueForm,
    lines: &[Line],
    employee: &db::employees::Employee,
    errors: serde_json::Value,
) -> Result<Response, AppError> {
    let lang = doc_lang(st, f.doc_lang.as_deref(), employee).await;
    let agreement = agreement(st, &lang).await?;
    let values = values(st, &lang, employee, &issuer_name(&me.user), "…").await?;
    let html = docs::preview_html(
        &agreement.body,
        &values,
        &doc_items(st, &lang, lines).await,
        &st.i18n.section(&lang, "pdf."),
    )?;
    let printer = db::settings::get(&st.pool, "print.printer")
        .await?
        .unwrap_or_default();
    let items: Vec<_> = lines
        .iter()
        .map(|l| json!({ "asset": l.asset, "condition": cond_str(l.condition), "note": l.note }))
        .collect();
    let ctx = json!({
        "employee": employee, "items": items, "doc_lang": lang, "agreement": agreement, "agreement_html": html,
        "printer_set": !printer.trim().is_empty(), "errors": errors, "nav": "issue",
    });
    Ok((status, st.render("pages/issue/review.html", jv(&ctx))?).into_response())
}

async fn items_page(
    st: &AppState,
    status: StatusCode,
    employee: &db::employees::Employee,
    lines: &[Line],
    form_error: String,
) -> Result<Response, AppError> {
    let assets: Vec<_> = lines.iter().map(|l| &l.asset).collect();
    let ctx = json!({ "employee": employee, "items": assets, "conditions": CONDITIONS, "errors": { "_form": form_error }, "nav": "issue" });
    Ok((status, st.render("pages/issue/items.html", jv(&ctx))?).into_response())
}

async fn review(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let f = IssueForm::parse(f);
    let employee = db::employees::get(&st.pool, f.employee_id).await?;
    if employee.is_gone() {
        return Err(AppError::Conflict("error.employee_gone".into()));
    }
    let lang = ui_lang(&st, &me.user).await;
    let lines = load_lines(&st, &f).await?;
    if lines.is_empty() {
        return items_page(
            &st,
            StatusCode::UNPROCESSABLE_ENTITY,
            &employee,
            &lines,
            st.t(&lang, "error.no_items", &[]),
        )
        .await;
    }
    if let Some(m) = lines
        .iter()
        .find_map(|l| unavailable_msg(&st, &lang, &l.asset))
    {
        return items_page(&st, StatusCode::CONFLICT, &employee, &lines, m).await;
    }
    review_page(&st, &me, StatusCode::OK, &f, &lines, &employee, json!({})).await
}

/// Is dit precies dezelfde uitgifte die net al is gedaan (dubbelklik, terug-knop)? Dan: ga naar die uitgifte.
async fn same_recent_issue(st: &AppState, employee_id: i64, asset_ids: &[i64]) -> Option<i64> {
    let mut want = asset_ids.to_vec();
    want.sort();
    for i in db::issues::recent_issues(&st.pool, 20).await.ok()? {
        if i.employee_id == employee_id && is_recent(&i.issued_at) {
            let (_, items) = db::issues::get_issue(&st.pool, i.id).await.ok()?;
            let mut have: Vec<i64> = items.iter().map(|x| x.asset_id).collect();
            have.sort();
            if have == want {
                return Some(i.id);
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
    let f = IssueForm::parse(f);
    let lang_ui = ui_lang(&st, &me.user).await;
    let employee = db::employees::get(&st.pool, f.employee_id).await?;
    if employee.is_gone() {
        return Err(AppError::Conflict("error.employee_gone".into()));
    }
    let screen = match f.mode.as_str() {
        "screen" => true,
        "paper" => false,
        _ => return Err(AppError::Invalid("error.invalid".into())),
    };
    let lines = load_lines(&st, &f).await?;
    if lines.is_empty() {
        return items_page(
            &st,
            StatusCode::UNPROCESSABLE_ENTITY,
            &employee,
            &lines,
            st.t(&lang_ui, "error.no_items", &[]),
        )
        .await;
    }
    // Dubbele uitgifte netjes afvangen (dubbelklik/terug-knop): bestaat dezelfde uitgifte net al, ga ernaartoe.
    if let Some(m) = lines
        .iter()
        .find_map(|l| unavailable_msg(&st, &lang_ui, &l.asset))
    {
        if let Some(id) = same_recent_issue(&st, employee.id, &f.asset_ids).await {
            return Ok(redirect(&format!("/issues/{id}")));
        }
        return review_page(
            &st,
            &me,
            StatusCode::CONFLICT,
            &f,
            &lines,
            &employee,
            json!({ "_form": m }),
        )
        .await;
    }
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
    let reference = db::new_reference('I');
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
    let values = values(&st, &lang, &employee, &issuer_name(&me.user), &reference).await?;
    let job = DocJob::new(
        &st,
        &lang,
        agr.body.clone(),
        values,
        doc_items(&st, &lang, &lines).await,
        signature,
    )
    .await?;
    let stored = render_and_store(&st, job, &reference).await?;

    let new = NewIssue {
        reference: reference.clone(),
        employee_id: employee.id,
        items: lines
            .iter()
            .map(|l| NewIssueItem {
                asset_id: l.asset.id,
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
    let issue_id = match db::issues::create_issue(&st.pool, &me.actor(), &new).await {
        Ok(id) => id,
        Err(e) => {
            let _ = tokio::fs::remove_file(&stored.abs).await; // niets half opgeslagen
            if matches!(e, db::Error::Conflict(_)) {
                if let Some(id) = same_recent_issue(&st, employee.id, &f.asset_ids).await {
                    return Ok(redirect(&format!("/issues/{id}")));
                }
                let fresh = load_lines(&st, &f).await?;
                let m = fresh
                    .iter()
                    .find_map(|l| unavailable_msg(&st, &lang_ui, &l.asset))
                    .unwrap_or_else(|| {
                        st.t(
                            &lang_ui,
                            "error.not_available",
                            &[("status", String::new())],
                        )
                    });
                return review_page(
                    &st,
                    &me,
                    StatusCode::CONFLICT,
                    &f,
                    &fresh,
                    &employee,
                    json!({ "_form": m }),
                )
                .await;
            }
            return Err(e.into());
        }
    };
    tracing::info!(issue = %reference, items = lines.len(), pdf_ms = stored.render_ms as u64, total_ms = t0.elapsed().as_millis() as u64, "uitgifte afgerond");

    let to = format!("/issues/{issue_id}");
    if screen {
        return Ok(redirect(&to));
    }
    // Printfout ≠ uitgiftefout: de uitgifte blijft geldig, het document blijft 'pending'.
    let (issue, _) = db::issues::get_issue(&st.pool, issue_id).await?;
    let doc_id = issue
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
    let (issue, items) = db::issues::get_issue(&st.pool, id).await?;
    let document = match issue.document_id {
        Some(d) => Some(db::documents::get(&st.pool, d).await?),
        None => None,
    };
    let employee = db::employees::get(&st.pool, issue.employee_id).await?;
    let ctx = json!({ "issue": issue, "items": items, "document": document, "employee": employee, "nav": "issue" });
    Ok(st
        .render("pages/issue/detail.html", jv(&ctx))?
        .into_response())
}

#[cfg(test)]
mod tests {
    use crate::{build_state, config::Config, web};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    const SIG: &[u8] = include_bytes!("../../../crates/docs/testdata/signature.png");

    struct Env {
        app: axum::Router,
        pool: db::Pool,
        token: String,
        csrf: String,
        dir: std::path::PathBuf,
    }

    fn npages(pdf: &[u8]) -> u32 {
        let p = std::env::temp_dir().join(format!("crovus-be3-npages-{}.pdf", std::process::id()));
        std::fs::write(&p, pdf).unwrap();
        let n = docs::page_count(std::path::Path::new("qpdf"), &p).unwrap();
        let _ = std::fs::remove_file(&p);
        n
    }

    async fn setup(name: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("crovus-be3-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        cfg.paths.data_dir = dir.clone();
        let st = build_state(cfg).await.unwrap();
        let actor = db::Actor {
            user_id: None,
            username: "test".into(),
        };
        let uid = db::users::create(
            &st.pool,
            &actor,
            &db::users::NewUser {
                username: "ina".into(),
                display_name: "Ina Issuer".into(),
                role: db::users::Role::Admin,
                auth: db::users::AuthKind::Local,
                password: Some("correct-horse-battery".into()),
            },
        )
        .await
        .unwrap();
        let (token, csrf) = db::users::create_session(&st.pool, uid, 1).await.unwrap();
        // Nooit fysiek printen: een printer die niet bestaat.
        db::settings::set_many(
            &st.pool,
            &actor,
            &[("print.printer", "Bestaat-Niet-Crovus-Test"), ("company.name", "Test BV")],
        )
        .await
        .unwrap();
        Env {
            pool: st.pool.clone(),
            app: web::router(st),
            token,
            csrf,
            dir,
        }
    }

    async fn call(
        e: &Env,
        method: &str,
        path: &str,
        body: Vec<(String, String)>,
    ) -> (u16, axum::http::HeaderMap, Vec<u8>) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", format!("sid={}", e.token))
            .header("x-csrf-token", &e.csrf)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(serde_urlencoded::to_string(&body).unwrap()))
            .unwrap();
        let resp = e.app.clone().oneshot(req).await.unwrap();
        let (s, h) = (resp.status().as_u16(), resp.headers().clone());
        (
            s,
            h,
            axum::body::to_bytes(resp.into_body(), 50_000_000)
                .await
                .unwrap()
                .to_vec(),
        )
    }

    fn kv(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    async fn mk_asset(e: &Env, tag: &str) -> i64 {
        let a = db::Actor {
            user_id: None,
            username: "test".into(),
        };
        db::assets::create(
            &e.pool,
            &a,
            &db::assets::AssetInput {
                asset_type_id: 1,
                brand: "Dell".into(),
                model: "Latitude".into(),
                serial_number: format!("SN-{tag}"),
                asset_tag: tag.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn asset_scan_opens_exact_match_and_filters_partial_match() {
        let e = setup("asset-scan").await;
        let id = mk_asset(&e, "SCAN-100").await;

        let (status, headers, _) = call(
            &e,
            "GET",
            "/assets/scan?q=SCAN-100&asset_type_id=1&status=available",
            vec![],
        )
        .await;
        assert_eq!(status, 303);
        assert_eq!(
            headers.get("location").unwrap().to_str().unwrap(),
            format!("/assets/{id}"),
        );

        let (status, headers, _) = call(
            &e,
            "GET",
            "/assets/scan?q=SCAN&asset_type_id=1&status=available",
            vec![],
        )
        .await;
        assert_eq!(status, 303);
        let location = headers.get("location").unwrap().to_str().unwrap();
        assert_eq!(location, "/assets?q=SCAN&asset_type_id=1&status=available");
        let (status, _, body) = call(&e, "GET", location, vec![]).await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&body).contains("SCAN-100"));

        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[tokio::test]
    async fn issue_review_without_items_shows_error() {
        let e = setup("issue-no-items").await;
        let actor = db::Actor {
            user_id: None,
            username: "test".into(),
        };
        let employee = db::employees::create_manual(
            &e.pool,
            &actor,
            "Test Employee",
            None,
            None,
            Some("E-1"),
        )
        .await
        .unwrap();

        let (status, _, body) = call(
            &e,
            "POST",
            "/issue/review",
            kv(&[("employee_id", &employee.to_string())]),
        )
        .await;
        assert_eq!(status, 422);
        assert!(String::from_utf8_lossy(&body).contains("Add at least one item."));

        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[tokio::test]
    async fn issue_and_return_flow() {
        let e = setup("flow").await;
        let a = db::Actor {
            user_id: None,
            username: "test".into(),
        };
        let emp = db::employees::create_manual(
            &e.pool,
            &a,
            "Zoë \"Z\" Müller",
            None,
            Some("Kitchen"),
            Some("E-7"),
        )
        .await
        .unwrap();
        let ids = [
            mk_asset(&e, "T1").await,
            mk_asset(&e, "T2").await,
            mk_asset(&e, "T3").await,
        ];
        let sig = format!("data:image/png;base64,{}", {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(SIG)
        });

        // scannen: bekend, onbekend
        let (s, _, b) = call(&e, "POST", "/issue/scan", kv(&[("code", "t1")])).await;
        assert_eq!(s, 200);
        assert!(
            String::from_utf8_lossy(&b).contains(&format!("value=\"{}\"", ids[0])),
            "{}",
            String::from_utf8_lossy(&b)
        );
        let (_, _, b) = call(&e, "POST", "/issue/scan", kv(&[("code", "NOPE")])).await;
        assert!(String::from_utf8_lossy(&b).contains("NOPE"));

        // review
        let eid = emp.to_string();
        let idstr: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        let mut form = kv(&[("employee_id", &eid), ("doc_lang", "nl")]);
        for i in &idstr {
            form.push(("asset_ids".into(), i.clone()));
            form.push((format!("condition_{i}"), "good".into()));
        }
        let (s, _, b) = call(&e, "POST", "/issue/review", form.clone()).await;
        assert_eq!(s, 200, "{}", String::from_utf8_lossy(&b));
        assert!(String::from_utf8_lossy(&b).contains("Zoë &quot;Z&quot; Müller"));

        // verouderde agreement_id (tekst intussen gewijzigd): 409, niets opgeslagen
        let mut stale = form.clone();
        stale.extend(kv(&[("mode", "paper"), ("agreement_id", "999999")]));
        assert_eq!(call(&e, "POST", "/issue", stale).await.0, 409);
        assert!(
            db::issues::recent_issues(&e.pool, 10)
                .await
                .unwrap()
                .is_empty()
        );

        // zonder handtekening: 422
        let mut f1 = form.clone();
        f1.push(("mode".into(), "screen".into()));
        assert_eq!(call(&e, "POST", "/issue", f1).await.0, 422);

        // B-008: volledig transparante PNG (400x150) is geen handtekening
        let mut blank = form.clone();
        blank.extend(kv(&[("mode", "screen"), ("signature", "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAZAAAACWCAYAAADwkd5lAAAA/0lEQVR42u3BAQ0AAADCoPdPbQ8HFAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAC8GapDAAFXxVZPAAAAAElFTkSuQmCC")]));
        assert_eq!(call(&e, "POST", "/issue", blank).await.0, 422);

        // B-007: zonder bedrijfsnaam geen uitgifte (en niets opgeslagen)
        let actor = db::Actor { user_id: None, username: "test".into() };
        db::settings::set_many(&e.pool, &actor, &[("company.name", "")]).await.unwrap();
        let mut f_nc = form.clone();
        f_nc.extend(kv(&[("mode", "screen"), ("signature", &sig)]));
        let (s, _, _) = call(&e, "POST", "/issue", f_nc.clone()).await;
        assert_eq!(s, 422);
        assert_eq!(call(&e, "POST", "/issue/review", form.clone()).await.0, 422);
        assert!(db::issues::recent_issues(&e.pool, 10).await.unwrap().is_empty());
        db::settings::set_many(&e.pool, &actor, &[("company.name", "Test BV")]).await.unwrap();

        // afronden met handtekening, gemeten
        let mut f2 = form.clone();
        f2.extend(kv(&[("mode", "screen"), ("signature", &sig)]));
        let t = std::time::Instant::now();
        let (s, h, b) = call(&e, "POST", "/issue", f2.clone()).await;
        eprintln!(
            "UITGIFTE 3 items incl. PDF (handler, debug-build): {} ms",
            t.elapsed().as_millis()
        );
        assert_eq!(s, 303, "{}", String::from_utf8_lossy(&b));
        let loc = h.get("location").unwrap().to_str().unwrap().to_string();
        assert!(loc.starts_with("/issues/"));
        // dubbele post (dubbelklik/terug-knop): zelfde uitgifte, geen tweede
        let (s2, h2, _) = call(&e, "POST", "/issue", f2).await;
        assert_eq!(
            (s2, h2.get("location").unwrap().to_str().unwrap()),
            (303, loc.as_str())
        );
        assert_eq!(
            db::issues::recent_issues(&e.pool, 10).await.unwrap().len(),
            1
        );
        assert_eq!(call(&e, "GET", &loc, vec![]).await.0, 200);

        // document: PDF + hash
        let (issue, items) =
            db::issues::get_issue(&e.pool, loc.rsplit('/').next().unwrap().parse().unwrap())
                .await
                .unwrap();
        assert_eq!(items.len(), 3);
        let did = issue.document_id.unwrap();
        let (s, _, pdf) = call(&e, "GET", &format!("/documents/{did}/pdf"), vec![]).await;
        assert!(s == 200 && pdf.starts_with(b"%PDF-"));
        assert_eq!(
            db::documents::get(&e.pool, did).await.unwrap().sha256,
            docs::sha256_hex(&pdf)
        );
        let (_, _, b) = call(&e, "POST", &format!("/documents/{did}/verify"), vec![]).await;
        let h = db::documents::get(&e.pool, did).await.unwrap().sha256;
        assert!(
            String::from_utf8_lossy(&b).matches(h.as_str()).count() == 2,
            "stored en actual hash gelijk"
        );

        // al uitgegeven aan iemand anders: scan geeft melding, review 409
        let emp2 = db::employees::create_manual(&e.pool, &a, "Ander", None, None, None)
            .await
            .unwrap();
        let (_, _, b) = call(&e, "POST", "/issue/scan", kv(&[("code", "T1")])).await;
        assert!(
            String::from_utf8_lossy(&b).contains("Zoë"),
            "{}",
            String::from_utf8_lossy(&b)
        );
        let e2 = emp2.to_string();
        let (s, _, _) = call(
            &e,
            "POST",
            "/issue/review",
            kv(&[("employee_id", &e2), ("asset_ids", &idstr[0])]),
        )
        .await;
        assert_eq!(s, 409);

        // inname van 2 van 3, met 'missing' en handtekening
        let open = db::issues::open_items(&e.pool, emp).await.unwrap();
        assert_eq!(open.len(), 3);
        let (i0, i1) = (open[0].id.to_string(), open[1].id.to_string());
        let (s, h, _) = call(&e, "POST", "/return/scan", kv(&[("code", "T2")])).await;
        assert_eq!(s, 303);
        assert!(
            h.get("location")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&format!("/return/new?employee_id={emp}&select="))
        );
        let rf = |extra: Vec<(&str, &str)>| {
            let mut v = kv(&[
                ("employee_id", &eid),
                ("doc_lang", "de"),
                ("issue_item_ids", &i0),
                ("issue_item_ids", &i1),
            ]);
            v.push((format!("condition_{i0}"), "good".into()));
            v.push((format!("condition_{i1}"), "missing".into()));
            v.push((format!("note_{i1}"), "nergens te vinden".into()));
            v.extend(kv(&extra));
            v
        };
        assert_eq!(call(&e, "POST", "/return/review", rf(vec![])).await.0, 200);
        let (s, h, b) = call(
            &e,
            "POST",
            "/return",
            rf(vec![("mode", "screen"), ("signature", &sig)]),
        )
        .await;
        assert_eq!(s, 303, "{}", String::from_utf8_lossy(&b));
        let rloc = h.get("location").unwrap().to_str().unwrap().to_string();
        assert_eq!(call(&e, "GET", &rloc, vec![]).await.0, 200);
        let (s2, h2, _) = call(
            &e,
            "POST",
            "/return",
            rf(vec![("mode", "screen"), ("signature", &sig)]),
        )
        .await;
        assert_eq!(
            (s2, h2.get("location").unwrap().to_str().unwrap()),
            (303, rloc.as_str())
        );
        assert_eq!(db::issues::open_items(&e.pool, emp).await.unwrap().len(), 1);
        let lost = db::assets::get(&e.pool, open[1].asset_id).await.unwrap();
        assert_eq!(format!("{:?}", lost.status), "Lost");

        // papier: uitgifte blijft geldig bij printfout (onbestaande printer), document pending
        let p = mk_asset(&e, "P1").await.to_string();
        let (s, h, _) = call(
            &e,
            "POST",
            "/issue",
            kv(&[
                ("employee_id", &e2),
                ("asset_ids", &p),
                ("mode", "paper"),
                ("doc_lang", "en"),
            ]),
        )
        .await;
        assert_eq!(s, 303);
        assert!(
            h.get_all("set-cookie")
                .iter()
                .any(|c| c.to_str().unwrap().contains("flash")),
            "flash verwacht"
        );
        let (iss, _) = db::issues::get_issue(
            &e.pool,
            h.get("location")
                .unwrap()
                .to_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .parse()
                .unwrap(),
        )
        .await
        .unwrap();
        let d = db::documents::get(&e.pool, iss.document_id.unwrap())
            .await
            .unwrap();
        assert_eq!(format!("{:?}", d.status), "Pending");

        // scan-upload: .exe geweigerd, PNG-magic geaccepteerd (multipart)
        let boundary = "XBOUNDARYX";
        let mp = |payload: &[u8]| {
            let mut v = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"scan\"; filename=\"a.pdf\"\r\nContent-Type: application/pdf\r\n\r\n").into_bytes();
            v.extend(payload);
            v.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
            v
        };
        for (payload, ok) in [(b"MZ\x90\x00evil".to_vec(), false), (SIG.to_vec(), true)] {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/documents/{}/scan?_csrf={}", d.id, e.csrf))
                .header("cookie", format!("sid={}", e.token))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp(&payload)))
                .unwrap();
            let r = e.app.clone().oneshot(req).await.unwrap();
            assert_eq!(r.status().as_u16(), 303);
            let st = format!(
                "{:?}",
                db::documents::get(&e.pool, d.id).await.unwrap().status
            );
            assert_eq!(st == "SignedPaperScan", ok, "{st}");
        }
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[tokio::test]
    async fn settings_flow() {
        let e = setup("settings").await;
        for p in [
            "/settings/letterhead",
            "/settings/agreements",
            "/settings/printer",
            "/settings/agreements/new?kind=issue&lang=nl",
        ] {
            assert_eq!(call(&e, "GET", p, vec![]).await.0, 200, "{p}");
        }
        // printer is een keuzelijst van lokale printers, geen vrij tekstveld
        assert!(String::from_utf8(call(&e, "GET", "/settings/printer", vec![]).await.2).unwrap().contains(r#"<select class="select" id="f-printer""#));
        // onbekende placeholder: 422; geldig: nieuwe actieve versie
        let bad = kv(&[
            ("kind", "issue"),
            ("lang", "nl"),
            ("name", "Eigen"),
            ("body", "# X\n\n{{nope}}"),
        ]);
        assert_eq!(call(&e, "POST", "/settings/agreements", bad).await.0, 422);
        let mid = kv(&[
            ("kind", "issue"),
            ("lang", "nl"),
            ("name", "Eigen"),
            ("body", "# X\n\nhi {{items_table}} er"),
        ]);
        assert_eq!(call(&e, "POST", "/settings/agreements", mid).await.0, 422);
        let good = kv(&[
            ("kind", "issue"),
            ("lang", "nl"),
            ("name", "Eigen"),
            (
                "body",
                "# X\n\n{{employee_name}}\n\n{{items_table}}\n\n{{employee_signature}}",
            ),
        ]);
        assert_eq!(call(&e, "POST", "/settings/agreements", good).await.0, 303);
        let all = db::documents::list_agreements(&e.pool).await.unwrap();
        let mine = all.iter().find(|a| a.name == "Eigen").unwrap();
        assert!(mine.is_active);
        let (s, _, pdf) = call(
            &e,
            "GET",
            &format!("/settings/agreements/{}/preview.pdf", mine.id),
            vec![],
        )
        .await;
        assert!(s == 200 && pdf.starts_with(b"%PDF-"));
        // briefpapier: geldig 1 pagina, 2 pagina's geweigerd
        let boundary = "XB";
        let up = |kind: &str, file: &[u8]| {
            let mut v = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\n{kind}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.pdf\"\r\nContent-Type: application/pdf\r\n\r\n").into_bytes();
            v.extend(file);
            v.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
            v
        };
        let post = |body: Vec<u8>| {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/settings/letterhead?_csrf={}", e.csrf))
                .header("cookie", format!("sid={}", e.token))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap();
            e.app.clone().oneshot(req)
        };
        let lh = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/letterhead.pdf")).unwrap();
        assert_eq!(post(up("first", &lh)).await.unwrap().status().as_u16(), 303);
        assert_eq!(db::documents::letterheads(&e.pool).await.unwrap().len(), 1);
        assert_eq!(
            post(up("first", b"%PDF-1.4 kapot"))
                .await
                .unwrap()
                .status()
                .as_u16(),
            422
        );
        assert_eq!(
            post(up("first", b"MZ")).await.unwrap().status().as_u16(),
            422
        );
        assert_eq!(
            call(&e, "GET", "/settings/letterhead/first/pdf", vec![])
                .await
                .0,
            200
        );
        let (s, _, pdf) = call(&e, "GET", "/settings/letterhead/preview.pdf", vec![]).await;
        assert!(s == 200 && pdf.starts_with(b"%PDF-"));
        // B-017: precies 2 pagina's, met en zonder briefpapier (andere topmarge).
        assert_eq!(npages(&pdf), 2, "voorbeeld met briefpapier");
        assert_eq!(
            call(&e, "POST", "/settings/letterhead/first/delete", vec![])
                .await
                .0,
            303
        );
        assert!(
            db::documents::letterheads(&e.pool)
                .await
                .unwrap()
                .is_empty()
        );
        let (_, _, pdf) = call(&e, "GET", "/settings/letterhead/preview.pdf", vec![]).await;
        assert_eq!(npages(&pdf), 2, "voorbeeld zonder briefpapier");
        // printtest naar een printer die niet bestaat: fout in het fragment, geen afdruk
        let (s, _, b) = call(
            &e,
            "POST",
            "/settings/printer/test",
            kv(&[("printer", "Bestaat-Niet-Crovus-Test")]),
        )
        .await;
        assert_eq!(s, 200);
        assert!(String::from_utf8_lossy(&b).contains("printer"));
        let _ = std::fs::remove_dir_all(&e.dir);
    }

}
