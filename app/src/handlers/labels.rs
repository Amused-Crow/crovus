//! Eigenaar: BE1. Labels: tags genereren, label-PDF, printen.
use super::{
    assets::{PAGE_SIZE, page_of, pages},
    documents::support::{jv, ui_lang},
};
use crate::web::{Admin, AppError, AppState, Issuer, field, flash, redirect};
use axum::{
    Form, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use db::assets::AssetFilter;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

type Pairs = Vec<(String, String)>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/labels", get(index))
        .route("/labels/tags", post(assign_tags))
        .route("/labels/pdf", post(pdf))
        .route("/labels/print", post(print))
        .route("/settings/labels", get(settings).post(save_settings))
        .route("/settings/labels/test", post(test_label))
}

fn selected(pairs: &Pairs, name: &str) -> Vec<i64> {
    let mut seen = HashSet::new();
    pairs
        .iter()
        .filter(|(key, _)| key == name || (name == "ids[]" && key == "ids"))
        .flat_map(|(_, value)| value.split(','))
        .filter_map(|value| value.parse::<i64>().ok().filter(|id| *id > 0))
        .filter(|id| seen.insert(*id))
        .collect()
}

fn ids_csv(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

async fn index(
    State(st): State<AppState>,
    _me: Issuer,
    Query(q): Query<Pairs>,
) -> Result<Response, AppError> {
    let page = page_of(&q);
    let preselected = selected(&q, "ids");
    let missing = if q.iter().any(|(key, _)| key == "missing") {
        field(&q, "missing") == "1"
    } else {
        preselected.is_empty()
    };
    let search = field(&q, "q").trim().to_string();
    let filter = AssetFilter {
        q: (!search.is_empty()).then_some(search.clone()),
        asset_type_id: None,
        status: None,
        missing_tag: missing,
        limit: PAGE_SIZE,
        offset: (page - 1) * PAGE_SIZE,
    };
    let (assets, total) = if preselected.is_empty() {
        db::assets::list(&st.pool, &filter).await?
    } else {
        let mut assets = Vec::with_capacity(preselected.len());
        for id in &preselected {
            assets.push(db::assets::get(&st.pool, *id).await?);
        }
        let total = assets.len() as i64;
        (assets, total)
    };
    let mode = db::settings::get(&st.pool, "labels.mode")
        .await?
        .unwrap_or_else(|| "sheet".into());
    let ctx = json!({
        "assets": assets, "total": total, "page": page, "pages": pages(total), "q": search,
        "missing": missing, "selected": preselected, "ids_csv": ids_csv(&selected(&q, "ids")),
        "mode": mode, "skip_options": (0..=20).map(|n| [n.to_string(), n.to_string()]).collect::<Vec<_>>(),
        "nav": "assets",
    });
    Ok(st
        .render("pages/labels/index.html", jv(&ctx))?
        .into_response())
}

fn valid_prefix(prefix: &str) -> bool {
    (1..=10).contains(&prefix.chars().count())
        && prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

async fn assign_tags(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let ids = selected(&f, "ids[]");
    if ids.is_empty() {
        return Err(AppError::Invalid("labels.select_one".into()));
    }
    let prefix = db::settings::get(&st.pool, "labels.prefix")
        .await?
        .unwrap_or_else(|| "A-".into());
    if !valid_prefix(&prefix) {
        return Err(AppError::Invalid("labels.invalid_prefix".into()));
    }
    let assigned = db::assets::assign_tags(&st.pool, &me.actor(), &ids, &prefix).await?;
    Ok(flash(
        redirect(&format!("/labels?ids={}", ids_csv(&ids))),
        "ok",
        "labels.tags_created",
        &[("n", assigned.len().to_string())],
    ))
}

async fn make_pdf(st: &AppState, f: &Pairs) -> Result<(Vec<u8>, usize), AppError> {
    let ids = selected(f, "ids[]");
    if ids.is_empty() {
        return Err(AppError::Invalid("labels.select_one".into()));
    }
    let company = db::settings::get(&st.pool, "company.name")
        .await?
        .unwrap_or_default();
    let mut labels = Vec::with_capacity(ids.len());
    for id in ids {
        let asset = db::assets::get(&st.pool, id).await?;
        let Some(tag) = asset.asset_tag else {
            return Err(AppError::Invalid("labels.generate_first".into()));
        };
        labels.push(docs::labels::Label {
            tag,
            title: format!("{} {}", asset.brand, asset.model)
                .trim()
                .to_string(),
            company: company.clone(),
        });
    }
    let all = db::settings::get_all(&st.pool).await?;
    let layout = match all
        .get("labels.mode")
        .map(String::as_str)
        .unwrap_or("sheet")
    {
        "sheet" => {
            let skip = field(f, "skip").parse::<u32>().unwrap_or(0);
            if skip > 20 {
                return Err(AppError::Invalid("labels.invalid_skip".into()));
            }
            docs::labels::Layout::Sheet { skip }
        }
        "printer" => docs::labels::Layout::Printer {
            width_mm: all
                .get("labels.width_mm")
                .and_then(|v| v.parse().ok())
                .unwrap_or(62.0),
            height_mm: all
                .get("labels.height_mm")
                .and_then(|v| v.parse().ok())
                .unwrap_or(29.0),
        },
        _ => return Err(AppError::Invalid("labels.invalid_mode".into())),
    };
    let count = labels.len();
    let pdf = tokio::task::spawn_blocking(move || docs::labels::render(&labels, &layout))
        .await
        .map_err(|e| AppError::Internal(e.into()))??;
    Ok((pdf, count))
}

async fn pdf(
    State(st): State<AppState>,
    _me: Issuer,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let (pdf, _) = make_pdf(&st, &f).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"labels.pdf\"",
            ),
        ],
        pdf,
    )
        .into_response())
}

async fn print(
    State(st): State<AppState>,
    me: Issuer,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let ids = selected(&f, "ids[]");
    let to = format!("/labels?ids={}&missing=0", ids_csv(&ids));
    let (pdf, count) = make_pdf(&st, &f).await?;
    let printer = db::settings::get(&st.pool, "labels.printer")
        .await?
        .unwrap_or_default();
    let path = st
        .cfg
        .paths
        .data_dir
        .join("tmp")
        .join(format!("labels-{}.pdf", &docs::sha256_hex(&pdf)[..12]));
    let result = tokio::task::spawn_blocking(move || {
        docs::write_atomic(&path, &pdf)?;
        let result = docs::print_pdf(&path, &printer);
        let _ = std::fs::remove_file(path);
        result
    })
    .await
    .map_err(|e| AppError::Internal(e.into()))?;
    if let Err(error) = result {
        tracing::warn!(error = %format!("{error:#}"), "labels printen mislukt");
        return Ok(flash(redirect(&to), "error", "error.printer", &[]));
    }
    db::audit::record(
        &st.pool,
        &me.actor(),
        "labels.print",
        "labels",
        None,
        json!({ "count": count }),
    )
    .await?;
    Ok(flash(redirect(&to), "ok", "labels.print_ok", &[]))
}

#[derive(Clone)]
struct SettingsForm {
    prefix: String,
    mode: String,
    width: String,
    height: String,
    printer: String,
}

impl SettingsForm {
    fn from_pairs(f: &Pairs) -> Self {
        Self {
            prefix: field(f, "prefix").trim().into(),
            mode: field(f, "mode").into(),
            width: field(f, "width_mm").trim().into(),
            height: field(f, "height_mm").trim().into(),
            printer: field(f, "printer").trim().into(),
        }
    }

    fn validate(&self) -> BTreeMap<String, String> {
        let mut errors = BTreeMap::new();
        if !valid_prefix(&self.prefix) {
            errors.insert("prefix".into(), "labels.invalid_prefix".into());
        }
        if !matches!(self.mode.as_str(), "sheet" | "printer") {
            errors.insert("mode".into(), "labels.invalid_mode".into());
        }
        if self.mode == "printer" {
            if !self
                .width
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && (20.0..=150.0).contains(&n))
            {
                errors.insert("width_mm".into(), "labels.invalid_width".into());
            }
            if !self
                .height
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && (15.0..=150.0).contains(&n))
            {
                errors.insert("height_mm".into(), "labels.invalid_height".into());
            }
        }
        if self.printer.chars().count() > 127 || self.printer.chars().any(char::is_control) {
            errors.insert("printer".into(), "error.invalid".into());
        }
        errors
    }
}

async fn stored_settings(st: &AppState) -> Result<SettingsForm, AppError> {
    let all = db::settings::get_all(&st.pool).await?;
    Ok(SettingsForm {
        prefix: all["labels.prefix"].clone(),
        mode: all["labels.mode"].clone(),
        width: all["labels.width_mm"].clone(),
        height: all["labels.height_mm"].clone(),
        printer: all["labels.printer"].clone(),
    })
}

fn os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

async fn settings_page(
    st: &AppState,
    values: SettingsForm,
    errors: BTreeMap<String, String>,
    status: StatusCode,
) -> Result<Response, AppError> {
    let printers = tokio::task::spawn_blocking(docs::list_printers)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let missing = !values.printer.is_empty() && !printers.contains(&values.printer);
    let mut options: Vec<[String; 2]> = printers.iter().map(|p| [p.clone(), p.clone()]).collect();
    if missing {
        options.push([values.printer.clone(), values.printer.clone()]);
    }
    let ctx = json!({
        "values": { "prefix": values.prefix, "mode": values.mode, "width_mm": values.width,
                    "height_mm": values.height, "printer": values.printer },
        "errors": errors, "options": options, "none_found": printers.is_empty(), "missing": missing,
        "os": os_name(), "nav": "settings",
    });
    Ok((status, st.render("pages/settings/labels.html", jv(&ctx))?).into_response())
}

async fn settings(State(st): State<AppState>, _me: Admin) -> Result<Response, AppError> {
    settings_page(
        &st,
        stored_settings(&st).await?,
        BTreeMap::new(),
        StatusCode::OK,
    )
    .await
}

async fn save_settings(
    State(st): State<AppState>,
    me: Admin,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let values = SettingsForm::from_pairs(&f);
    let errors = values.validate();
    if !errors.is_empty() {
        return settings_page(&st, values, errors, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    db::settings::set_many(
        &st.pool,
        &me.actor(),
        &[
            ("labels.prefix", &values.prefix),
            ("labels.mode", &values.mode),
            ("labels.width_mm", &values.width),
            ("labels.height_mm", &values.height),
            ("labels.printer", &values.printer),
        ],
    )
    .await?;
    Ok(flash(
        redirect("/settings/labels"),
        "ok",
        "settings.saved",
        &[],
    ))
}

async fn test_label(
    State(st): State<AppState>,
    me: Admin,
    Form(f): Form<Pairs>,
) -> Result<Response, AppError> {
    let values = SettingsForm::from_pairs(&f);
    let lang = ui_lang(&st, &me.user).await;
    if !values.validate().is_empty() {
        let ctx = json!({ "ok": false, "message": st.t(&lang, "error.invalid", &[]) });
        return Ok(st
            .render("pages/documents/_print_result.html", jv(&ctx))?
            .into_response());
    }
    let company = db::settings::get(&st.pool, "company.name")
        .await?
        .unwrap_or_default();
    let layout = if values.mode == "sheet" {
        docs::labels::Layout::Sheet { skip: 0 }
    } else {
        docs::labels::Layout::Printer {
            width_mm: values.width.parse().unwrap_or(62.0),
            height_mm: values.height.parse().unwrap_or(29.0),
        }
    };
    let pdf = tokio::task::spawn_blocking(move || {
        docs::labels::render(
            &[docs::labels::Label {
                tag: "TEST-00001".into(),
                title: "Testlabel".into(),
                company,
            }],
            &layout,
        )
    })
    .await
    .map_err(|e| AppError::Internal(e.into()))??;
    let path = st.cfg.paths.data_dir.join("tmp").join("labels-test.pdf");
    let printer = values.printer;
    let ok = tokio::task::spawn_blocking(move || {
        docs::write_atomic(&path, &pdf)?;
        let result = docs::print_pdf(&path, &printer);
        let _ = std::fs::remove_file(path);
        result
    })
    .await
    .map_err(|e| AppError::Internal(e.into()))?
    .is_ok();
    let message = st.t(
        &lang,
        if ok {
            "labels.print_ok"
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testutil::*;
    use db::{assets::AssetInput, users::Role};

    async fn asset(f: &Fx, serial: &str) -> i64 {
        db::assets::create(
            &f.state.pool,
            &db::Actor::system(),
            &AssetInput {
                asset_type_id: 1,
                brand: "Dell".into(),
                model: "Latitude".into(),
                serial_number: serial.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn labels_routes_tags_pdf_settings_and_roles() {
        let f = fx().await;
        user(&f, "admin", Role::Admin).await;
        user(&f, "issuer", Role::Issuer).await;
        user(&f, "viewer", Role::Readonly).await;
        let (admin, admin_csrf) = login(&f, "admin").await;
        let (issuer, issuer_csrf) = login(&f, "issuer").await;
        let (viewer, viewer_csrf) = login(&f, "viewer").await;
        let id = asset(&f, "S-LABEL-1").await;

        assert_eq!(
            send(&f, "GET", "/labels", Some(&issuer), &[], "")
                .await
                .status,
            StatusCode::OK
        );
        let body = format!("ids%5B%5D={id}&skip=0");
        let tagged = send(
            &f,
            "POST",
            "/labels/tags",
            Some(&issuer),
            &[("x-csrf-token", &issuer_csrf)],
            &body,
        )
        .await;
        assert_eq!(tagged.status, StatusCode::SEE_OTHER);
        assert_eq!(
            db::assets::get(&f.state.pool, id)
                .await
                .unwrap()
                .asset_tag
                .as_deref(),
            Some("A-00001")
        );

        let pdf = send(
            &f,
            "POST",
            "/labels/pdf",
            Some(&issuer),
            &[("x-csrf-token", &issuer_csrf)],
            &body,
        )
        .await;
        assert_eq!(pdf.status, StatusCode::OK, "{}", pdf.body);
        assert_eq!(
            pdf.headers.get(header::CONTENT_TYPE).unwrap(),
            "application/pdf"
        );
        assert!(pdf.body.starts_with("%PDF"));
        let untagged = asset(&f, "S-LABEL-2").await;
        let bad = send(
            &f,
            "POST",
            "/labels/pdf",
            Some(&issuer),
            &[("x-csrf-token", &issuer_csrf)],
            &format!("ids%5B%5D={untagged}&skip=0"),
        )
        .await;
        assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);

        let selected = send(
            &f,
            "GET",
            &format!("/labels?ids={id}&missing=0&q=bestaat-niet"),
            Some(&issuer),
            &[],
            "",
        )
        .await;
        assert_eq!(selected.status, StatusCode::OK);
        assert!(selected.body.contains("S-LABEL-1"));

        assert_eq!(
            send(&f, "GET", "/settings/labels", Some(&admin), &[], "")
                .await
                .status,
            StatusCode::OK
        );
        let invalid = "prefix=bad+prefix&mode=sheet&width_mm=62&height_mm=29&printer=";
        assert_eq!(
            send(
                &f,
                "POST",
                "/settings/labels",
                Some(&admin),
                &[("x-csrf-token", &admin_csrf)],
                invalid
            )
            .await
            .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let sheet = "prefix=A-&mode=sheet&width_mm=&height_mm=&printer=";
        assert_eq!(
            send(
                &f,
                "POST",
                "/settings/labels",
                Some(&admin),
                &[("x-csrf-token", &admin_csrf)],
                sheet
            )
            .await
            .status,
            StatusCode::SEE_OTHER
        );
        let valid = "prefix=X-&mode=printer&width_mm=60&height_mm=30&printer=";
        assert_eq!(
            send(
                &f,
                "POST",
                "/settings/labels",
                Some(&admin),
                &[("x-csrf-token", &admin_csrf)],
                valid
            )
            .await
            .status,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            db::settings::get(&f.state.pool, "labels.prefix")
                .await
                .unwrap()
                .as_deref(),
            Some("X-")
        );

        assert_eq!(
            send(&f, "GET", "/labels", Some(&viewer), &[], "")
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        for route in ["/labels/tags", "/labels/pdf", "/labels/print"] {
            assert_eq!(
                send(
                    &f,
                    "POST",
                    route,
                    Some(&viewer),
                    &[("x-csrf-token", &viewer_csrf)],
                    &body
                )
                .await
                .status,
                StatusCode::FORBIDDEN,
                "{route}"
            );
        }
    }
}
