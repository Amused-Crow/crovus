//! Assettypes, eigen velden, assets, zoeken/scannen, historie en import.
use crate::{Actor, Error, Pool, Result, audit, employees};
use serde::{Deserialize, Serialize};
use sqlx::Acquire;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AssetStatus {
    Available,
    Issued,
    Defective,
    Retired,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Date,
    Bool,
    Select,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AssetType {
    pub id: i64,
    pub name: String,
    pub builtin_key: Option<String>,
    /// Aantal assets van dit type (voor lijst en verwijder-check).
    pub asset_count: i64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct FieldDef {
    pub id: i64,
    pub asset_type_id: i64,
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    /// Alleen bij Select: één optie per regel.
    pub options: String,
    pub required: bool,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FieldDefInput {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    pub options: String,
    pub required: bool,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Asset {
    pub id: i64,
    pub asset_type_id: i64,
    pub type_name: String,
    pub type_builtin_key: Option<String>,
    pub brand: String,
    pub model: String,
    pub serial_number: Option<String>,
    pub imei: Option<String>,
    pub asset_tag: Option<String>,
    pub purchase_date: Option<String>,
    pub status: AssetStatus,
    pub notes: String,
    pub created_at: String,
    pub updated_at: String,
    /// Huidige houder (open issue_item), anders None.
    pub holder_employee_id: Option<i64>,
    pub holder_name: Option<String>,
}

/// Invoer voor aanmaken/bewerken. Lege strings worden NULL (serial, imei, tag, datum).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AssetInput {
    pub asset_type_id: i64,
    pub brand: String,
    pub model: String,
    pub serial_number: String,
    pub imei: String,
    pub asset_tag: String,
    pub purchase_date: String,
    pub notes: String,
    /// (field_id, waarde); lege waarde = verwijderen. Verplichte velden van het type worden gecontroleerd → Invalid.
    pub fields: Vec<(i64, String)>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AssetFilter {
    /// Zoekt (LIKE) in merk, model, serienummer, IMEI, tag, notities en houdernaam.
    pub q: Option<String>,
    pub asset_type_id: Option<i64>,
    pub status: Option<AssetStatus>,
    /// Alleen assets zonder assettag.
    pub missing_tag: bool,
    /// 0 = geen limiet (export).
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldValue {
    pub def: FieldDef,
    pub value: Option<String>,
}

/// Eén regel historie (per asset of per medewerker), nieuwste eerst.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct HistoryRow {
    pub at: String,
    /// "issue" of "return"
    pub kind: String,
    pub issue_id: Option<i64>,
    pub return_id: Option<i64>,
    pub reference: String,
    pub employee_id: i64,
    pub employee_name: String,
    pub asset_id: i64,
    pub asset_label: String,
    pub condition: String,
    pub note: String,
    pub by_name: String,
    pub document_id: Option<i64>,
}

// ---------- assettypes en eigen velden ----------

macro_rules! type_select {
    () => {
        "SELECT t.id, t.name, t.builtin_key, (SELECT COUNT(*) FROM assets a WHERE a.asset_type_id = t.id) AS asset_count FROM asset_types t "
    };
}

pub async fn list_types(pool: &Pool) -> Result<Vec<AssetType>> {
    Ok(
        sqlx::query_as(concat!(type_select!(), "ORDER BY t.name COLLATE NOCASE"))
            .fetch_all(pool)
            .await?,
    )
}
pub async fn get_type(pool: &Pool, id: i64) -> Result<AssetType> {
    sqlx::query_as(concat!(type_select!(), "WHERE t.id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)
}
pub async fn create_type(pool: &Pool, actor: &Actor, name: &str) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("error.name_required".into()));
    }
    let mut tx = crate::begin(pool).await?;
    let id = insert_type(&mut tx, name)
        .await
        .map_err(|e| crate::unique(e, &[("asset_types.name", "error.duplicate_name")]))?;
    audit::write(
        &mut tx,
        actor,
        "asset_type.create",
        "asset_type",
        Some(id),
        serde_json::json!({ "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
async fn insert_type(
    conn: &mut sqlx::SqliteConnection,
    name: &str,
) -> std::result::Result<i64, sqlx::Error> {
    sqlx::query_scalar("INSERT INTO asset_types (name, created_at) VALUES (?, ?) RETURNING id")
        .bind(name)
        .bind(crate::now())
        .fetch_one(conn)
        .await
}
/// Standaardtypes (builtin_key) hebben een vertaalde weergavenaam en kunnen niet hernoemd worden.
pub async fn rename_type(pool: &Pool, actor: &Actor, id: i64, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("error.name_required".into()));
    }
    let mut tx = crate::begin(pool).await?;
    let (old, builtin): (String, Option<String>) =
        sqlx::query_as("SELECT name, builtin_key FROM asset_types WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    if builtin.is_some() {
        return Err(Error::Invalid("error.builtin_type".into()));
    }
    sqlx::query("UPDATE asset_types SET name = ? WHERE id = ?")
        .bind(name)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| crate::unique(e, &[("asset_types.name", "error.duplicate_name")]))?;
    audit::write(
        &mut tx,
        actor,
        "asset_type.rename",
        "asset_type",
        Some(id),
        serde_json::json!({ "from": old, "to": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
/// Conflict("error.type_in_use") als er assets van dit type zijn.
pub async fn delete_type(pool: &Pool, actor: &Actor, id: i64) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let name: String = sqlx::query_scalar("SELECT name FROM asset_types WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assets WHERE asset_type_id = ?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if n > 0 {
        return Err(Error::Conflict("error.type_in_use".into()));
    }
    sqlx::query("DELETE FROM asset_types WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        actor,
        "asset_type.delete",
        "asset_type",
        Some(id),
        serde_json::json!({ "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

macro_rules! field_select {
    () => {
        "SELECT id, asset_type_id, key, label, kind, options, required, sort_order FROM asset_type_fields "
    };
}

pub async fn list_fields(pool: &Pool, asset_type_id: i64) -> Result<Vec<FieldDef>> {
    Ok(sqlx::query_as(concat!(
        field_select!(),
        "WHERE asset_type_id = ? ORDER BY sort_order, id"
    ))
    .bind(asset_type_id)
    .fetch_all(pool)
    .await?)
}

/// Controleert en normaliseert een veld-definitie (opties alleen bij Select, één per regel).
fn check_field(f: &FieldDefInput) -> Result<(String, String, String)> {
    let key = f.key.trim().to_string();
    let valid_key = key.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !valid_key {
        return Err(Error::Invalid("error.field_key".into()));
    }
    let label = f.label.trim().to_string();
    if label.is_empty() {
        return Err(Error::Invalid("error.name_required".into()));
    }
    let options = if f.kind == FieldKind::Select {
        let o: Vec<&str> = f
            .options
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if o.is_empty() {
            return Err(Error::Invalid("error.options_required".into()));
        }
        o.join("\n")
    } else {
        String::new()
    };
    Ok((key, label, options))
}

pub async fn create_field(
    pool: &Pool,
    actor: &Actor,
    asset_type_id: i64,
    f: &FieldDefInput,
) -> Result<i64> {
    let (key, label, options) = check_field(f)?;
    let mut tx = crate::begin(pool).await?;
    let t: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM asset_types WHERE id = ?")
        .bind(asset_type_id)
        .fetch_one(&mut *tx)
        .await?;
    if t == 0 {
        return Err(Error::NotFound);
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO asset_type_fields (asset_type_id, key, label, kind, options, required, sort_order) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(asset_type_id)
    .bind(&key)
    .bind(&label)
    .bind(f.kind)
    .bind(options)
    .bind(f.required)
    .bind(f.sort_order)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, &[("asset_type_fields", "error.duplicate_key")]))?;
    audit::write(
        &mut tx,
        actor,
        "asset_field.create",
        "asset_type",
        Some(asset_type_id),
        serde_json::json!({ "field_id": id, "key": key, "kind": f.kind }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
/// Sleutel en soort van een veld met bestaande waarden liggen vast (Conflict("error.field_in_use")); de rest mag altijd.
pub async fn update_field(
    pool: &Pool,
    actor: &Actor,
    field_id: i64,
    f: &FieldDefInput,
) -> Result<()> {
    let (key, label, options) = check_field(f)?;
    let mut tx = crate::begin(pool).await?;
    let old: FieldDef = sqlx::query_as(concat!(field_select!(), "WHERE id = ?"))
        .bind(field_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    if old.key != key || old.kind != f.kind {
        let used: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM asset_field_values WHERE field_id = ?")
                .bind(field_id)
                .fetch_one(&mut *tx)
                .await?;
        if used > 0 {
            return Err(Error::Conflict("error.field_in_use".into()));
        }
    }
    sqlx::query("UPDATE asset_type_fields SET key = ?, label = ?, kind = ?, options = ?, required = ?, sort_order = ? WHERE id = ?")
        .bind(&key)
        .bind(&label)
        .bind(f.kind)
        .bind(options)
        .bind(f.required)
        .bind(f.sort_order)
        .bind(field_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| crate::unique(e, &[("asset_type_fields", "error.duplicate_key")]))?;
    audit::write(
        &mut tx,
        actor,
        "asset_field.update",
        "asset_type",
        Some(old.asset_type_id),
        serde_json::json!({ "field_id": field_id, "key": key }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
pub async fn delete_field(pool: &Pool, actor: &Actor, field_id: i64) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let old: FieldDef = sqlx::query_as(concat!(field_select!(), "WHERE id = ?"))
        .bind(field_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    sqlx::query("DELETE FROM asset_type_fields WHERE id = ?")
        .bind(field_id)
        .execute(&mut *tx)
        .await?; // waarden: ON DELETE CASCADE
    audit::write(
        &mut tx,
        actor,
        "asset_field.delete",
        "asset_type",
        Some(old.asset_type_id),
        serde_json::json!({ "field_id": field_id, "key": old.key }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// ---------- assets ----------

macro_rules! asset_where {
    () => {
        "WHERE (?1 IS NULL OR a.brand LIKE ?1 ESCAPE '\\' OR a.model LIKE ?1 ESCAPE '\\' OR (a.brand || ' ' || a.model) LIKE ?1 ESCAPE '\\' \
            OR a.serial_number LIKE ?1 ESCAPE '\\' OR a.imei LIKE ?1 ESCAPE '\\' OR a.asset_tag LIKE ?1 ESCAPE '\\' \
            OR a.notes LIKE ?1 ESCAPE '\\' OR e.name LIKE ?1 ESCAPE '\\' OR t.name LIKE ?1 ESCAPE '\\') \
         AND (?2 IS NULL OR a.asset_type_id = ?2) AND (?3 IS NULL OR a.status = ?3) \
         AND (?4 = 0 OR a.asset_tag IS NULL) "
    };
}

/// Geeft (pagina, totaal aantal).
pub async fn list(pool: &Pool, filter: &AssetFilter) -> Result<(Vec<Asset>, i64)> {
    let pattern = filter
        .q
        .as_deref()
        .and_then(crate::opt)
        .map(|q| crate::like(&q));
    let total: i64 = sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM assets a JOIN asset_types t ON t.id = a.asset_type_id \
         LEFT JOIN issue_items ii ON ii.asset_id = a.id AND ii.returned_at IS NULL \
         LEFT JOIN issues i ON i.id = ii.issue_id LEFT JOIN employees e ON e.id = i.employee_id ",
        asset_where!()
    ))
    .bind(&pattern)
    .bind(filter.asset_type_id)
    .bind(filter.status)
    .bind(filter.missing_tag)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query_as(concat!(
        asset_select!(),
        asset_where!(),
        "ORDER BY t.name COLLATE NOCASE, a.brand COLLATE NOCASE, a.model COLLATE NOCASE, a.id \
         LIMIT CASE WHEN ?5 > 0 THEN ?5 ELSE -1 END OFFSET ?6"
    ))
    .bind(&pattern)
    .bind(filter.asset_type_id)
    .bind(filter.status)
    .bind(filter.missing_tag)
    .bind(filter.limit)
    .bind(filter.offset.max(0))
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}
pub async fn get(pool: &Pool, id: i64) -> Result<Asset> {
    let mut conn = pool.acquire().await?;
    get_conn(&mut conn, id).await
}
async fn get_conn(conn: &mut sqlx::SqliteConnection, id: i64) -> Result<Asset> {
    sqlx::query_as(concat!(asset_select!(), "WHERE a.id = ?"))
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or(Error::NotFound)
}
/// Scanveld: exacte match (hoofdletterongevoelig) op asset_tag, dan serial_number, dan imei.
pub async fn find_by_code(pool: &Pool, code: &str) -> Result<Option<Asset>> {
    let code = code.trim();
    if code.is_empty() {
        return Ok(None);
    }
    Ok(sqlx::query_as(concat!(
        asset_select!(),
        "WHERE a.asset_tag = ?1 COLLATE NOCASE OR a.serial_number = ?1 COLLATE NOCASE OR a.imei = ?1 \
         ORDER BY CASE WHEN a.asset_tag = ?1 COLLATE NOCASE THEN 0 WHEN a.serial_number = ?1 COLLATE NOCASE THEN 1 ELSE 2 END LIMIT 1"
    ))
    .bind(code)
    .fetch_optional(pool)
    .await?)
}
/// Alle eigen velden van het type van het asset, met waarde indien gezet.
pub async fn field_values(pool: &Pool, asset_id: i64) -> Result<Vec<FieldValue>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        #[sqlx(flatten)]
        def: FieldDef,
        value: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT f.id, f.asset_type_id, f.key, f.label, f.kind, f.options, f.required, f.sort_order, v.value AS value \
         FROM assets a JOIN asset_type_fields f ON f.asset_type_id = a.asset_type_id \
         LEFT JOIN asset_field_values v ON v.asset_id = a.id AND v.field_id = f.id \
         WHERE a.id = ? ORDER BY f.sort_order, f.id",
    )
    .bind(asset_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| FieldValue {
            def: r.def,
            value: r.value,
        })
        .collect())
}

const DUP: &[(&str, &str)] = &[
    ("ux_assets_serial", "error.duplicate_serial"),
    ("ux_assets_tag", "error.duplicate_tag"),
    ("ux_assets_imei", "error.duplicate_imei"),
    ("assets.serial_number", "error.duplicate_serial"),
    ("assets.asset_tag", "error.duplicate_tag"),
    ("assets.imei", "error.duplicate_imei"),
];

/// Genormaliseerde invoer: lege strings → None, datum gecontroleerd.
struct Clean {
    serial: Option<String>,
    imei: Option<String>,
    tag: Option<String>,
    date: Option<String>,
}
fn clean(i: &AssetInput) -> Result<Clean> {
    let c = Clean {
        serial: crate::opt(&i.serial_number),
        imei: crate::opt(&i.imei),
        tag: crate::opt(&i.asset_tag),
        date: crate::opt(&i.purchase_date),
    };
    if c.date.as_deref().is_some_and(|d| !crate::valid_date(d)) {
        return Err(Error::Invalid("error.invalid_date".into()));
    }
    let long = |v: &str, max: usize| v.chars().count() > max;
    if long(&i.brand, 100) || long(&i.model, 100) || long(&i.serial_number, 64) || long(&i.imei, 64) || long(&i.asset_tag, 64) || long(&i.notes, 2000) {
        return Err(Error::Invalid("error.too_long".into()));
    }
    // Een asset zonder enige naam of code is niet te vinden of te scannen.
    if [i.brand.trim(), i.model.trim()].iter().all(|v| v.is_empty()) && c.serial.is_none() && c.imei.is_none() && c.tag.is_none() {
        return Err(Error::Invalid("error.identification_required".into()));
    }
    Ok(c)
}

/// Valideert de eigen velden tegen de definities van het type en schrijft ze weg (lege waarde = verwijderen).
async fn save_fields(
    tx: &mut sqlx::SqliteConnection,
    asset_id: i64,
    type_id: i64,
    input: &[(i64, String)],
) -> Result<()> {
    let defs: Vec<FieldDef> = sqlx::query_as(concat!(field_select!(), "WHERE asset_type_id = ?"))
        .bind(type_id)
        .fetch_all(&mut *tx)
        .await?;
    // Waarden van velden van een ander type (na typewissel) vervallen.
    sqlx::query("DELETE FROM asset_field_values WHERE asset_id = ? AND field_id NOT IN (SELECT id FROM asset_type_fields WHERE asset_type_id = ?)")
        .bind(asset_id)
        .bind(type_id)
        .execute(&mut *tx)
        .await?;
    for (fid, _) in input {
        if !defs.iter().any(|d| d.id == *fid) {
            return Err(Error::Invalid("error.field_invalid".into()));
        }
    }
    for d in &defs {
        let given = input
            .iter()
            .rev()
            .find(|(f, _)| *f == d.id)
            .map(|(_, v)| v.trim().to_string());
        // Niet meegestuurd (bv. import, of ongevinkt vakje): bestaande waarde blijft, behalve bij Bool.
        let value = match (d.kind, given) {
            (FieldKind::Bool, v) => Some(
                if matches!(v.as_deref(), Some("1" | "true" | "on" | "yes")) {
                    "1"
                } else {
                    "0"
                }
                .to_string(),
            ),
            (_, v) => v,
        };
        let Some(value) = value else {
            if d.required {
                let has: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM asset_field_values WHERE asset_id = ? AND field_id = ?",
                )
                .bind(asset_id)
                .bind(d.id)
                .fetch_one(&mut *tx)
                .await?;
                if has == 0 {
                    return Err(Error::Invalid("error.field_required".into()));
                }
            }
            continue;
        };
        if value.is_empty() {
            if d.required {
                return Err(Error::Invalid("error.field_required".into()));
            }
            sqlx::query("DELETE FROM asset_field_values WHERE asset_id = ? AND field_id = ?")
                .bind(asset_id)
                .bind(d.id)
                .execute(&mut *tx)
                .await?;
            continue;
        }
        // Komma-decimaal (8,5) wordt als 8.5 opgeslagen.
        let value = if d.kind == FieldKind::Number { value.replace(',', ".") } else { value };
        let ok = match d.kind {
            FieldKind::Text | FieldKind::Bool => value.chars().count() <= 500,
            FieldKind::Number => value.parse::<f64>().is_ok_and(f64::is_finite),
            FieldKind::Date => crate::valid_date(&value),
            FieldKind::Select => d.options.lines().any(|o| o == value),
        };
        if !ok {
            return Err(Error::Invalid("error.field_invalid".into()));
        }
        sqlx::query("INSERT INTO asset_field_values (asset_id, field_id, value) VALUES (?, ?, ?) ON CONFLICT(asset_id, field_id) DO UPDATE SET value = excluded.value")
            .bind(asset_id)
            .bind(d.id)
            .bind(value)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

async fn type_exists(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<()> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM asset_types WHERE id = ?")
        .bind(id)
        .fetch_one(tx)
        .await?;
    if n == 0 {
        Err(Error::Invalid("error.invalid_type".into()))
    } else {
        Ok(())
    }
}

/// Conflict("error.duplicate_serial" / "error.duplicate_tag" / "error.duplicate_imei") bij dubbele codes.
pub async fn create(pool: &Pool, actor: &Actor, input: &AssetInput) -> Result<i64> {
    let c = clean(input)?;
    let mut tx = crate::begin(pool).await?;
    type_exists(&mut tx, input.asset_type_id).await?;
    let ts = crate::now();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO assets (asset_type_id, brand, model, serial_number, imei, asset_tag, purchase_date, notes, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) RETURNING id",
    )
    .bind(input.asset_type_id)
    .bind(input.brand.trim())
    .bind(input.model.trim())
    .bind(&c.serial)
    .bind(&c.imei)
    .bind(&c.tag)
    .bind(&c.date)
    .bind(input.notes.trim())
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, DUP))?;
    save_fields(&mut tx, id, input.asset_type_id, &input.fields).await?;
    audit::write(
        &mut tx,
        actor,
        "asset.create",
        "asset",
        Some(id),
        serde_json::json!({ "brand": input.brand.trim(), "model": input.model.trim(), "serial_number": c.serial, "asset_tag": c.tag }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
pub async fn update(pool: &Pool, actor: &Actor, id: i64, input: &AssetInput) -> Result<()> {
    let c = clean(input)?;
    let mut tx = crate::begin(pool).await?;
    let old = get_conn(&mut tx, id).await?;
    type_exists(&mut tx, input.asset_type_id).await?;
    // Bij een uitgegeven asset zou een typewissel de eigen velden wissen terwijl het in gebruik is.
    if old.asset_type_id != input.asset_type_id && old.status == AssetStatus::Issued {
        return Err(Error::Invalid("error.type_locked".into()));
    }
    sqlx::query(
        "UPDATE assets SET asset_type_id = ?, brand = ?, model = ?, serial_number = ?, imei = ?, asset_tag = ?, purchase_date = ?, notes = ?, updated_at = ? WHERE id = ?",
    )
    .bind(input.asset_type_id)
    .bind(input.brand.trim())
    .bind(input.model.trim())
    .bind(&c.serial)
    .bind(&c.imei)
    .bind(&c.tag)
    .bind(&c.date)
    .bind(input.notes.trim())
    .bind(crate::now())
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| crate::unique(e, DUP))?;
    save_fields(&mut tx, id, input.asset_type_id, &input.fields).await?;
    // Alleen wat veranderd is (oud → nieuw); notities alleen als vlag, kunnen lang zijn.
    let mut changes = serde_json::Map::new();
    let mut diff = |name: &str, a: Option<&str>, b: Option<&str>| {
        if a != b {
            changes.insert(name.into(), serde_json::json!([a, b]));
        }
    };
    diff("brand", Some(&old.brand), Some(input.brand.trim()));
    diff("model", Some(&old.model), Some(input.model.trim()));
    diff(
        "serial_number",
        old.serial_number.as_deref(),
        c.serial.as_deref(),
    );
    diff("imei", old.imei.as_deref(), c.imei.as_deref());
    diff("asset_tag", old.asset_tag.as_deref(), c.tag.as_deref());
    diff(
        "purchase_date",
        old.purchase_date.as_deref(),
        c.date.as_deref(),
    );
    if old.asset_type_id != input.asset_type_id {
        changes.insert(
            "asset_type_id".into(),
            serde_json::json!([old.asset_type_id, input.asset_type_id]),
        );
    }
    if old.notes != input.notes.trim() {
        changes.insert("notes".into(), serde_json::json!("changed"));
    }
    audit::write(
        &mut tx,
        actor,
        "asset.update",
        "asset",
        Some(id),
        serde_json::json!({ "changes": changes }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Kent oplopende tags toe aan de geselecteerde assets die nog geen tag hebben.
pub async fn assign_tags(
    pool: &Pool,
    actor: &Actor,
    ids: &[i64],
    prefix: &str,
) -> Result<Vec<(i64, String)>> {
    let mut tx = crate::begin(pool).await?;
    let tags: Vec<String> =
        sqlx::query_scalar("SELECT asset_tag FROM assets WHERE asset_tag IS NOT NULL")
            .fetch_all(&mut *tx)
            .await?;
    let mut next = tags
        .iter()
        .filter_map(|tag| {
            let head = tag.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| tag.get(prefix.len()..)?.parse::<u64>().ok())
                .flatten()
        })
        .max()
        .unwrap_or(0)
        + 1;
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut assigned = Vec::new();
    for id in ids {
        let tag = format!("{prefix}{next:05}");
        let changed = sqlx::query(
            "UPDATE assets SET asset_tag = ?, updated_at = ? WHERE id = ? AND asset_tag IS NULL",
        )
        .bind(&tag)
        .bind(crate::now())
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| crate::unique(e, DUP))?
        .rows_affected();
        if changed == 0 {
            continue;
        }
        audit::write(
            &mut tx,
            actor,
            "asset.tag_assign",
            "asset",
            Some(id),
            serde_json::json!({ "asset_tag": tag }),
        )
        .await?;
        assigned.push((id, tag));
        next += 1;
    }
    tx.commit().await?;
    Ok(assigned)
}
/// Alleen Available/Defective/Retired/Lost; Invalid bij Issued of als het asset nu uitgegeven is.
pub async fn set_status(pool: &Pool, actor: &Actor, id: i64, status: AssetStatus) -> Result<()> {
    let mut tx = crate::begin(pool).await?;
    let old: AssetStatus = sqlx::query_scalar("SELECT status FROM assets WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    if status == AssetStatus::Issued || old == AssetStatus::Issued {
        return Err(Error::Invalid("error.invalid_status".into()));
    }
    sqlx::query("UPDATE assets SET status = ?, updated_at = ? WHERE id = ?")
        .bind(status)
        .bind(crate::now())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit::write(
        &mut tx,
        actor,
        "asset.status",
        "asset",
        Some(id),
        serde_json::json!({ "from": old, "to": status }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
pub async fn history(pool: &Pool, asset_id: i64) -> Result<Vec<HistoryRow>> {
    Ok(
        sqlx::query_as(history_sql!("ii.asset_id = ?1", "ii.asset_id = ?1"))
            .bind(asset_id)
            .fetch_all(pool)
            .await?,
    )
}

// ---------- import ----------

/// Eén regel uit CSV/XLSX, al gekoppeld aan velden (kolomkoppeling doet de app).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImportRow {
    /// Regelnummer in het bronbestand (voor foutmeldingen).
    pub line: usize,
    /// Typenaam; onbekend type wordt aangemaakt.
    pub type_name: String,
    pub brand: String,
    pub model: String,
    pub serial_number: String,
    pub imei: String,
    pub asset_tag: String,
    pub purchase_date: String,
    /// Leeg = available. Anders een AssetStatus-waarde of een vertaalde naam (app normaliseert).
    pub status: String,
    pub notes: String,
    /// Optioneel: huidige houder (e-mail of personeelsnummer). Gevonden → uitgifte met source 'import', zonder document.
    pub holder: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportReport {
    pub created: usize,
    /// Bestaand asset (zelfde serienummer of tag) bijgewerkt: opnieuw importeren maakt geen dubbelen.
    pub updated: usize,
    pub issued: usize,
    /// (regelnummer, i18n-sleutel van de fout). Foute regels worden overgeslagen; goede gaan door.
    pub errors: Vec<(usize, String)>,
}

/// Alles in één transactie. `dry_run = true` rolt aan het eind terug (voorbeeldweergave).
/// Per regel een savepoint: een foute regel laat de rest ongemoeid. Bestaand asset (serienummer, dan tag, dan IMEI) wordt
/// bijgewerkt met de gevulde velden; hetzelfde serienummer/tag twee keer in één bestand is een fout op de tweede regel.
/// ponytail: regels zonder serienummer, tag en IMEI kunnen niet gededupliceerd worden en maken bij elke import een nieuw asset.
pub async fn import(
    pool: &Pool,
    actor: &Actor,
    rows: &[ImportRow],
    dry_run: bool,
) -> Result<ImportReport> {
    let mut tx = crate::begin(pool).await?;
    let mut report = ImportReport::default();
    let mut seen: std::collections::HashSet<String> = Default::default();
    for row in rows {
        let mut sp = (&mut *tx).begin().await?;
        match import_row(&mut sp, row, &mut seen).await {
            Ok(outcome) => {
                sp.commit().await?;
                match outcome {
                    Outcome::Created { issued } => {
                        report.created += 1;
                        report.issued += usize::from(issued);
                    }
                    Outcome::Updated { issued } => {
                        report.updated += 1;
                        report.issued += usize::from(issued);
                    }
                }
            }
            Err(Error::Invalid(k) | Error::Conflict(k)) => {
                sp.rollback().await?;
                report.errors.push((row.line, k));
            }
            Err(e) => return Err(e),
        }
    }
    if dry_run {
        tx.rollback().await?;
    } else {
        audit::write(
            &mut tx,
            actor,
            "asset.import",
            "asset",
            None,
            serde_json::json!({ "created": report.created, "updated": report.updated, "issued": report.issued, "errors": report.errors.len() }),
        )
        .await?;
        tx.commit().await?;
    }
    Ok(report)
}

enum Outcome {
    Created { issued: bool },
    Updated { issued: bool },
}

fn parse_status(s: &str) -> Result<Option<AssetStatus>> {
    Ok(match s.trim().to_lowercase().as_str() {
        "" => None,
        "available" => Some(AssetStatus::Available),
        "issued" => Some(AssetStatus::Issued),
        "defective" => Some(AssetStatus::Defective),
        "retired" => Some(AssetStatus::Retired),
        "lost" => Some(AssetStatus::Lost),
        _ => return Err(Error::Invalid("error.invalid_status".into())),
    })
}

async fn import_row(
    tx: &mut sqlx::SqliteConnection,
    r: &ImportRow,
    seen: &mut std::collections::HashSet<String>,
) -> Result<Outcome> {
    let type_name = r.type_name.trim();
    if type_name.is_empty() {
        return Err(Error::Invalid("error.type_required".into()));
    }
    let input = AssetInput {
        brand: r.brand.clone(),
        model: r.model.clone(),
        serial_number: r.serial_number.clone(),
        imei: r.imei.clone(),
        asset_tag: r.asset_tag.clone(),
        purchase_date: r.purchase_date.clone(),
        notes: r.notes.clone(),
        ..Default::default()
    };
    let c = clean(&input)?;
    let status = parse_status(&r.status)?;
    // Dubbel in hetzelfde bestand.
    for (kind, v) in [("s", &c.serial), ("t", &c.tag), ("i", &c.imei)] {
        if let Some(v) = v
            && !seen.insert(format!("{kind}:{}", v.to_lowercase()))
        {
            return Err(Error::Conflict(
                match kind {
                    "s" => "error.duplicate_serial",
                    "t" => "error.duplicate_tag",
                    _ => "error.duplicate_imei",
                }
                .into(),
            ));
        }
    }
    let holder = match crate::opt(&r.holder) {
        Some(h) => Some(
            employees::find_conn(tx, &h)
                .await?
                .ok_or_else(|| Error::Invalid("error.holder_not_found".into()))?,
        ),
        None => None,
    };
    if status == Some(AssetStatus::Issued) && holder.is_none() {
        return Err(Error::Invalid("error.issued_needs_holder".into()));
    }
    // Type opzoeken of aanmaken.
    let type_id: i64 =
        match sqlx::query_scalar("SELECT id FROM asset_types WHERE name = ? COLLATE NOCASE")
            .bind(type_name)
            .fetch_optional(&mut *tx)
            .await?
        {
            Some(id) => id,
            None => insert_type(tx, type_name).await?,
        };
    // Bestaand asset?
    let existing: Option<(i64, AssetStatus)> = sqlx::query_as(
        "SELECT id, status FROM assets WHERE (?1 IS NOT NULL AND serial_number = ?1 COLLATE NOCASE) \
            OR (?2 IS NOT NULL AND asset_tag = ?2 COLLATE NOCASE) OR (?3 IS NOT NULL AND imei = ?3) \
         ORDER BY CASE WHEN serial_number = ?1 COLLATE NOCASE THEN 0 WHEN asset_tag = ?2 COLLATE NOCASE THEN 1 ELSE 2 END LIMIT 1",
    )
    .bind(&c.serial)
    .bind(&c.tag)
    .bind(&c.imei)
    .fetch_optional(&mut *tx)
    .await?;
    let ts = crate::now();
    let (asset_id, created, was_issued) = match existing {
        Some((id, old_status)) => {
            sqlx::query(
                "UPDATE assets SET asset_type_id = ?, brand = COALESCE(?, brand), model = COALESCE(?, model), \
                 serial_number = COALESCE(?, serial_number), imei = COALESCE(?, imei), asset_tag = COALESCE(?, asset_tag), \
                 purchase_date = COALESCE(?, purchase_date), notes = COALESCE(?, notes), updated_at = ? WHERE id = ?",
            )
            .bind(type_id)
            .bind(crate::opt(&r.brand))
            .bind(crate::opt(&r.model))
            .bind(&c.serial)
            .bind(&c.imei)
            .bind(&c.tag)
            .bind(&c.date)
            .bind(crate::opt(&r.notes))
            .bind(&ts)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| crate::unique(e, DUP))?;
            (id, false, old_status == AssetStatus::Issued)
        }
        None => {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO assets (asset_type_id, brand, model, serial_number, imei, asset_tag, purchase_date, notes, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9) RETURNING id",
            )
            .bind(type_id)
            .bind(r.brand.trim())
            .bind(r.model.trim())
            .bind(&c.serial)
            .bind(&c.imei)
            .bind(&c.tag)
            .bind(&c.date)
            .bind(r.notes.trim())
            .bind(&ts)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| crate::unique(e, DUP))?;
            (id, true, false)
        }
    };
    // Status en houder. Een uitgegeven asset verandert alleen via inname.
    let mut issued = false;
    if !was_issued {
        if let Some(h) = &holder {
            let reference = crate::new_reference('I');
            let issue_id: i64 = sqlx::query_scalar(
                "INSERT INTO issues (reference, employee_id, issued_by, issued_by_name, issued_at, lang, source, note) \
                 VALUES (?, ?, NULL, 'import', ?, 'en', 'import', '') RETURNING id",
            )
            .bind(&reference)
            .bind(h.id)
            .bind(&ts)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query("INSERT INTO issue_items (issue_id, asset_id) VALUES (?, ?)")
                .bind(issue_id)
                .bind(asset_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE assets SET status = 'issued' WHERE id = ?")
                .bind(asset_id)
                .execute(&mut *tx)
                .await?;
            issued = true;
        } else if let Some(s) = status.filter(|s| *s != AssetStatus::Issued) {
            sqlx::query("UPDATE assets SET status = ? WHERE id = ?")
                .bind(s)
                .bind(asset_id)
                .execute(&mut *tx)
                .await?;
        }
    }
    Ok(if created {
        Outcome::Created { issued }
    } else {
        Outcome::Updated { issued }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::employees;

    fn input(type_id: i64, serial: &str, tag: &str) -> AssetInput {
        AssetInput {
            asset_type_id: type_id,
            brand: "Dell".into(),
            model: "Latitude".into(),
            serial_number: serial.into(),
            asset_tag: tag.into(),
            ..Default::default()
        }
    }

    /// B-015: lengtelimiet, minstens één naam/code, komma-decimaal, geen typewissel bij uitgegeven asset.
    #[tokio::test]
    async fn input_validation_b015() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        let t = list_types(&p).await.unwrap();
        let (laptop, phone) = (t[0].id, t[1].id);
        let inv = |r: Result<i64>| match r {
            Err(Error::Invalid(k)) => k,
            other => panic!("{other:?}"),
        };
        let mut i = input(laptop, "S1", "T1");
        i.brand = "x".repeat(5000);
        assert_eq!(inv(create(&p, &a, &i).await), "error.too_long");
        let empty = AssetInput { asset_type_id: laptop, ..Default::default() };
        assert_eq!(inv(create(&p, &a, &empty).await), "error.identification_required");
        let f = create_field(&p, &a, laptop, &FieldDefInput { key: "gewicht".into(), label: "Gewicht".into(), kind: FieldKind::Number, options: String::new(), required: false, sort_order: 0 }).await.unwrap();
        let mut i = input(laptop, "S1", "T1");
        i.fields = vec![(f, "8,5".into())];
        let id = create(&p, &a, &i).await.unwrap();
        assert_eq!(field_values(&p, id).await.unwrap().iter().find(|v| v.def.id == f).unwrap().value.as_deref(), Some("8.5"));
        sqlx::query("UPDATE assets SET status = 'issued' WHERE id = ?").bind(id).execute(&p).await.unwrap();
        let moved = input(phone, "S1", "T1");
        assert!(matches!(update(&p, &a, id, &moved).await, Err(Error::Invalid(k)) if k == "error.type_locked"));
    }

    #[tokio::test]
    async fn types_fields_and_validation() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        let types = list_types(&p).await.unwrap();
        assert_eq!(types.len(), 10);
        let boat = create_type(&p, &a, "Roeiboot").await.unwrap();
        assert!(
            matches!(create_type(&p, &a, "roeiboot").await, Err(Error::Conflict(k)) if k == "error.duplicate_name")
        );
        let len = create_field(
            &p,
            &a,
            boat,
            &FieldDefInput {
                key: "lengte".into(),
                label: "Lengte".into(),
                kind: FieldKind::Number,
                options: "".into(),
                required: true,
                sort_order: 1,
            },
        )
        .await
        .unwrap();
        let kl = create_field(
            &p,
            &a,
            boat,
            &FieldDefInput {
                key: "klasse".into(),
                label: "Klasse".into(),
                kind: FieldKind::Select,
                options: "A\nB\n".into(),
                required: false,
                sort_order: 2,
            },
        )
        .await
        .unwrap();
        let bad_key = FieldDefInput {
            key: "Bad Key".into(),
            label: "x".into(),
            kind: FieldKind::Text,
            options: "".into(),
            required: false,
            sort_order: 0,
        };
        assert!(
            matches!(create_field(&p, &a, boat, &bad_key).await, Err(Error::Invalid(k)) if k == "error.field_key")
        );
        assert!(matches!(
            create_field(&p, &a, boat, &FieldDefInput { key: "lengte".into(), ..bad_key.clone() }).await,
            Err(Error::Conflict(k)) if k == "error.duplicate_key"
        ));
        // Verplicht veld ontbreekt / ongeldig getal / ongeldige optie.
        let mut inp = AssetInput {
            asset_type_id: boat,
            brand: "Vaarsport".into(),
            ..Default::default()
        };
        assert!(
            matches!(create(&p, &a, &inp).await, Err(Error::Invalid(k)) if k == "error.field_required")
        );
        inp.fields = vec![(len, "abc".into())];
        assert!(
            matches!(create(&p, &a, &inp).await, Err(Error::Invalid(k)) if k == "error.field_invalid")
        );
        inp.fields = vec![(len, "8.5".into()), (kl, "Z".into())];
        assert!(
            matches!(create(&p, &a, &inp).await, Err(Error::Invalid(k)) if k == "error.field_invalid")
        );
        inp.fields = vec![(len, "8.5".into()), (kl, "B".into())];
        let id = create(&p, &a, &inp).await.unwrap(); // mislukte pogingen lieten niets achter
        assert_eq!(
            list(
                &p,
                &AssetFilter {
                    limit: 50,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .1,
            1
        );
        let fv = field_values(&p, id).await.unwrap();
        assert_eq!(
            fv.iter()
                .map(|f| f.value.clone().unwrap())
                .collect::<Vec<_>>(),
            ["8.5", "B"]
        );
        // Sleutel/soort vast zodra er waarden zijn; label mag wel.
        let mut upd = FieldDefInput {
            key: "lengte".into(),
            label: "Lengte (m)".into(),
            kind: FieldKind::Number,
            options: "".into(),
            required: true,
            sort_order: 1,
        };
        update_field(&p, &a, len, &upd).await.unwrap();
        upd.kind = FieldKind::Text;
        assert!(
            matches!(update_field(&p, &a, len, &upd).await, Err(Error::Conflict(k)) if k == "error.field_in_use")
        );
        // Type in gebruik.
        assert!(
            matches!(delete_type(&p, &a, boat).await, Err(Error::Conflict(k)) if k == "error.type_in_use")
        );
        assert!(
            matches!(rename_type(&p, &a, types[0].id, "Nieuw").await, Err(Error::Invalid(k)) if k == "error.builtin_type")
        );
        delete_field(&p, &a, kl).await.unwrap();
        let other = create_type(&p, &a, "Leeg").await.unwrap();
        delete_type(&p, &a, other).await.unwrap();
    }

    #[tokio::test]
    async fn crud_duplicates_scan_and_status() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor {
            user_id: None,
            username: "tester".into(),
        };
        let id = create(&p, &a, &input(1, "SN-123", "T-1")).await.unwrap();
        // Dubbel serienummer (hoofdletterongevoelig) en tag → duidelijke fout, niets aangemaakt.
        assert!(
            matches!(create(&p, &a, &input(1, "sn-123", "")).await, Err(Error::Conflict(k)) if k == "error.duplicate_serial")
        );
        assert!(
            matches!(create(&p, &a, &input(1, "", "t-1")).await, Err(Error::Conflict(k)) if k == "error.duplicate_tag")
        );
        let mut bad = input(1, "", "");
        bad.purchase_date = "2026-13-40".into();
        assert!(
            matches!(create(&p, &a, &bad).await, Err(Error::Invalid(k)) if k == "error.invalid_date")
        );
        bad.purchase_date.clear();
        bad.asset_type_id = 999;
        assert!(
            matches!(create(&p, &a, &bad).await, Err(Error::Invalid(k)) if k == "error.invalid_type")
        );
        // Lege serial/tag worden NULL en mogen vaker voorkomen.
        create(&p, &a, &input(1, " ", "")).await.unwrap();
        create(&p, &a, &input(1, "", "")).await.unwrap();
        // Scan: tag, serie en IMEI, hoofdletterongevoelig.
        let mut with_imei = input(2, "", "");
        with_imei.imei = "356938035643809".into();
        let phone = create(&p, &a, &with_imei).await.unwrap();
        assert_eq!(find_by_code(&p, "t-1").await.unwrap().unwrap().id, id);
        assert_eq!(find_by_code(&p, " sn-123 ").await.unwrap().unwrap().id, id);
        assert_eq!(
            find_by_code(&p, "356938035643809")
                .await
                .unwrap()
                .unwrap()
                .id,
            phone
        );
        assert!(find_by_code(&p, "onbekend").await.unwrap().is_none());
        assert!(find_by_code(&p, "").await.unwrap().is_none());
        // Zoeken: LIKE, wildcards zijn gewone tekens, filters.
        let f = |q: &str| AssetFilter {
            q: Some(q.into()),
            limit: 50,
            ..Default::default()
        };
        assert_eq!(list(&p, &f("dell lat")).await.unwrap().1, 4);
        assert_eq!(list(&p, &f("%")).await.unwrap().1, 0);
        assert_eq!(
            list(
                &p,
                &AssetFilter {
                    asset_type_id: Some(2),
                    limit: 50,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .1,
            1
        );
        assert_eq!(
            list(
                &p,
                &AssetFilter {
                    limit: 2,
                    offset: 2,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .0
            .len(),
            2
        );
        // Bijwerken en status.
        let mut upd = input(1, "SN-123", "T-1");
        upd.model = "Latitude 5440".into();
        update(&p, &a, id, &upd).await.unwrap();
        assert_eq!(get(&p, id).await.unwrap().model, "Latitude 5440");
        set_status(&p, &a, id, AssetStatus::Defective)
            .await
            .unwrap();
        assert!(matches!(
            set_status(&p, &a, id, AssetStatus::Issued).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            set_status(&p, &a, 999, AssetStatus::Retired).await,
            Err(Error::NotFound)
        ));
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_log WHERE entity = 'asset' AND entity_id = ?",
        )
        .bind(id)
        .fetch_one(&p)
        .await
        .unwrap();
        assert_eq!(n, 3); // create, update, status
        assert!(history(&p, id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn assign_tags_uses_prefix_sequence_and_skips_existing() {
        let p = crate::connect_memory().await.unwrap();
        let actor = Actor::system();
        let first = create(&p, &actor, &input(1, "S1", "")).await.unwrap();
        assert_eq!(
            assign_tags(&p, &actor, &[first], "A-").await.unwrap(),
            [(first, "A-00001".into())]
        );

        create(&p, &actor, &input(1, "S2", "A-00007"))
            .await
            .unwrap();
        create(&p, &actor, &input(1, "S3", "a-00009"))
            .await
            .unwrap();
        create(&p, &actor, &input(1, "S4", "B-00050"))
            .await
            .unwrap();
        create(&p, &actor, &input(1, "S5", "A-XYZ")).await.unwrap();
        let untagged = create(&p, &actor, &input(1, "S6", "")).await.unwrap();
        let tagged = find_by_code(&p, "A-00007").await.unwrap().unwrap().id;

        assert_eq!(
            assign_tags(&p, &actor, &[tagged, untagged], "A-")
                .await
                .unwrap(),
            [(untagged, "A-00010".into())]
        );
        assert!(
            assign_tags(&p, &actor, &[untagged, tagged], "A-")
                .await
                .unwrap()
                .is_empty()
        );
        let audits: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'asset.tag_assign'")
                .fetch_one(&p)
                .await
                .unwrap();
        assert_eq!(audits, 2);
    }

    #[tokio::test]
    async fn import_is_idempotent_and_reports_errors() {
        let p = crate::connect_memory().await.unwrap();
        let a = Actor::system();
        let emp = employees::create_manual(&p, &a, "Piet", Some("piet@x.nl"), None, Some("7"))
            .await
            .unwrap();
        let row = |line, ty: &str, serial: &str, holder: &str| ImportRow {
            line,
            type_name: ty.into(),
            brand: "HP".into(),
            serial_number: serial.into(),
            holder: holder.into(),
            ..Default::default()
        };
        let rows = vec![
            row(2, "Laptop", "A1", "piet@x.nl"),
            row(3, "Roeiboot", "A2", ""),
            row(4, "", "A3", ""),                // geen type
            row(5, "Laptop", "a1", ""),          // dubbel in bestand
            row(6, "Laptop", "A4", "niemand@x"), // houder onbekend
            ImportRow {
                status: "kapot".into(),
                ..row(7, "Laptop", "A5", "")
            },
        ];
        let dry = import(&p, &a, &rows, true).await.unwrap();
        assert_eq!((dry.created, dry.issued, dry.errors.len()), (2, 1, 4));
        assert_eq!(
            list(
                &p,
                &AssetFilter {
                    limit: 50,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .1,
            0
        ); // dry-run schreef niets
        let rep = import(&p, &a, &rows, false).await.unwrap();
        assert_eq!((rep.created, rep.updated, rep.issued), (2, 0, 1));
        let keys: Vec<_> = rep.errors.iter().map(|(l, k)| (*l, k.as_str())).collect();
        assert_eq!(
            keys,
            [
                (4, "error.type_required"),
                (5, "error.duplicate_serial"),
                (6, "error.holder_not_found"),
                (7, "error.invalid_status")
            ]
        );
        assert_eq!(
            find_by_code(&p, "A1")
                .await
                .unwrap()
                .unwrap()
                .holder_employee_id,
            Some(emp)
        );
        assert_eq!(
            find_by_code(&p, "A1").await.unwrap().unwrap().status,
            AssetStatus::Issued
        );
        // Nogmaals importeren: geen dubbelen, A1 blijft bij Piet (geen tweede uitgifte).
        let again = import(&p, &a, &rows[..2], false).await.unwrap();
        assert_eq!((again.created, again.updated, again.issued), (0, 2, 0));
        assert_eq!(
            list(
                &p,
                &AssetFilter {
                    limit: 50,
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .1,
            2
        );
        assert_eq!(
            history(&p, find_by_code(&p, "A1").await.unwrap().unwrap().id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(list_types(&p).await.unwrap().len(), 11); // Roeiboot aangemaakt
    }
}
