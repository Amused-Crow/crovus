//! Eigenaar: BE2. Auditlog inzien (alleen lezen, alleen beheerder).
use super::employees::{Me, PAGE_SIZE, glue, is_partial, pages};
use crate::web::{AppError, AppState};
use axum::{
    Router,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::get,
};
use db::{audit::AuditFilter, users::Role};
use serde::Deserialize;

pub fn routes() -> Router<AppState> {
    Router::new().route("/audit", get(list))
}

#[derive(Deserialize)]
struct Q {
    entity: Option<String>,
    entity_id: Option<String>,
    username: Option<String>,
    from: Option<String>,
    to: Option<String>,
    page: Option<i64>,
}

fn nonempty(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// 'YYYY-MM-DD' of niets (een ongeldige datum filtert dan niet i.p.v. de pagina te breken).
fn date(s: &Option<String>) -> Option<String> {
    let s = nonempty(s)?;
    let b = s.as_bytes();
    let ok = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        });
    ok.then_some(s)
}

async fn list(
    State(st): State<AppState>,
    me: Me,
    headers: HeaderMap,
    Query(q): Query<Q>,
) -> Result<Response, AppError> {
    me.require(Role::Admin)?;
    let page = q.page.unwrap_or(1).max(1);
    let filter = AuditFilter {
        entity: nonempty(&q.entity),
        entity_id: nonempty(&q.entity_id).and_then(|s| s.parse().ok()),
        username: nonempty(&q.username),
        from: date(&q.from),
        to: date(&q.to),
        limit: PAGE_SIZE,
        offset: (page - 1) * PAGE_SIZE,
    };
    let (entries, total) = db::audit::list(&st.pool, &filter).await?;
    let tpl = if is_partial(&headers) {
        "pages/audit/_rows.html"
    } else {
        "pages/audit/list.html"
    };
    let data = serde_json::json!({
        "entries": entries, "total": total, "page": page, "pages": pages(total),
        "filter": { "entity": filter.entity, "entity_id": filter.entity_id, "username": filter.username,
                    "from": filter.from, "to": filter.to },
    });
    Ok(glue::render(&st, &me, "audit", tpl, data)
        .await?
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_filter_accepts_only_iso_dates() {
        assert_eq!(
            date(&Some("2026-11-22".into())).as_deref(),
            Some("2026-11-22")
        );
        for bad in [
            "22-11-2026",
            "2026-11-2x",
            "",
            "2026/11/22",
            "2026-11-22; DROP",
        ] {
            assert!(date(&Some(bad.into())).is_none(), "{bad}");
        }
    }
}
