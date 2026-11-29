//! Eigenaar: BE1. `--demo`: vult een lege database met voorbeeldgegevens (typen, assets, medewerkers) voor een demo of test.
use db::{Actor, Pool, assets::AssetInput};

pub const DEMO_PASSWORD: &str = "demo-crovus-2026";

/// Idempotent: doet niets zodra er al assets of medewerkers zijn. De standaardtypes komen uit de migratie.
pub async fn seed(pool: &Pool) -> anyhow::Result<()> {
    // B-021: zonder gebruikers komt een tester er niet in. Alleen in demo-modus, alleen als er nog niemand is.
    // ponytail: vast demo-wachtwoord; productie gebruikt altijd `create-admin`.
    if db::users::list(pool).await?.is_empty() {
        let new = db::users::NewUser {
            username: "admin".into(),
            display_name: "Demo admin".into(),
            role: db::users::Role::Admin,
            auth: db::users::AuthKind::Local,
            password: Some(DEMO_PASSWORD.into()),
        };
        db::users::create(pool, &Actor::system(), &new).await?;
        tracing::warn!("demo-beheerder aangemaakt: admin / {DEMO_PASSWORD} — alleen voor demo/test");
        println!("Demo-login: admin / {DEMO_PASSWORD}");
    }
    if db::assets::list(pool, &db::assets::AssetFilter { limit: 1, ..Default::default() }).await?.1 > 0
        || db::employees::list(pool, None, db::employees::Show::All, 1, 0).await?.1 > 0
    {
        return Ok(());
    }
    let a = Actor::system();
    let types = db::assets::list_types(pool).await?;
    let by_key = |k: &str| types.iter().find(|t| t.builtin_key.as_deref() == Some(k)).map(|t| t.id);
    let (Some(laptop), Some(phone)) = (by_key("laptop"), by_key("phone")) else {
        anyhow::bail!("standaardtypes laptop/phone ontbreken");
    };
    // Een bedrijfsnaam is verplicht voor de overeenkomsten; alleen invullen als hij nog leeg is.
    if db::settings::get(pool, "company.name").await?.unwrap_or_default().is_empty() {
        db::settings::set_many(pool, &a, &[("company.name", "Demo B.V."), ("company.location", "Utrecht")]).await?;
    }
    let items = [
        (laptop, "Dell", "Latitude 5440", "DL5440A01", "", "LT-0001"),
        (laptop, "Dell", "Latitude 5440", "DL5440A02", "", "LT-0002"),
        (laptop, "Lenovo", "ThinkPad T14", "LNT14B01", "", "LT-0003"),
        (phone, "Apple", "iPhone 15", "", "356938035643809", "TF-0001"),
        (phone, "Samsung", "Galaxy A54", "", "490154203237518", "TF-0002"),
    ];
    for (t, brand, model, serial, imei, tag) in items {
        let input = AssetInput {
            asset_type_id: t,
            brand: brand.into(),
            model: model.into(),
            serial_number: serial.into(),
            imei: imei.into(),
            asset_tag: tag.into(),
            ..Default::default()
        };
        db::assets::create(pool, &a, &input).await?;
    }
    for (name, email, dept, nr) in [
        ("Anna de Vries", "anna.devries@example.test", "Verkoop", "1001"),
        ("Bram Jansen", "bram.jansen@example.test", "Techniek", "1002"),
        ("Chantal Bakker", "chantal.bakker@example.test", "Administratie", "1003"),
    ] {
        db::employees::create_manual(pool, &a, name, Some(email), Some(dept), Some(nr)).await?;
    }
    tracing::info!("demo-gegevens aangemaakt");
    Ok(())
}
