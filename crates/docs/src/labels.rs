//! Eigenaar: BE3. Assetlabels als PDF met QR-code en Code128.
use crate::{markdown::q, typst_pdf_from};
use anyhow::{Result, anyhow, bail};
use barcoders::{generators::svg::SVG, sym::code128::Code128};
use qrcode::{EcLevel, QrCode, render::svg};

pub struct Label {
    pub tag: String,
    pub title: String,
    pub company: String,
}

pub enum Layout {
    Sheet { skip: u32 },
    Printer { width_mm: f64, height_mm: f64 },
}

/// Rendert labels zonder briefpapier of nabewerking.
pub fn render(labels: &[Label], layout: &Layout) -> Result<Vec<u8>> {
    if labels.is_empty() {
        bail!("geen labels geselecteerd");
    }
    let src = match layout {
        Layout::Sheet { skip } => sheet_source(labels, *skip)?,
        Layout::Printer {
            width_mm,
            height_mm,
        } => printer_source(labels, *width_mm, *height_mm)?,
    };
    typst_pdf_from(src, &[])
}

fn sheet_source(labels: &[Label], skip: u32) -> Result<String> {
    if skip > 20 {
        bail!("skip moet tussen 0 en 20 liggen");
    }
    let mut src = String::from(
        "#set page(width: 210mm, height: 297mm, margin: 0mm)\n#set text(font: \"Libertinus Serif\", fill: black)\n",
    );
    let mut page = 0usize;
    for (index, label) in labels.iter().enumerate() {
        let position = skip as usize + index;
        let wanted_page = position / 21;
        if wanted_page != page {
            src.push_str("#pagebreak()\n");
            page = wanted_page;
        }
        let slot = position % 21;
        let x = 7.2 + (slot % 3) as f64 * 66.0;
        let y = 15.15 + (slot / 3) as f64 * 38.1;
        src.push_str(&label_source(label, x, y, 63.5, 38.1)?);
    }
    Ok(src)
}

fn printer_source(labels: &[Label], width_mm: f64, height_mm: f64) -> Result<String> {
    if !width_mm.is_finite() || !height_mm.is_finite() || width_mm <= 0.0 || height_mm <= 0.0 {
        bail!("ongeldige labelmaat");
    }
    let mut src = format!(
        "#set page(width: {width_mm:.3}mm, height: {height_mm:.3}mm, margin: 0mm)\n#set text(font: \"Libertinus Serif\", fill: black)\n"
    );
    for (index, label) in labels.iter().enumerate() {
        if index > 0 {
            src.push_str("#pagebreak()\n");
        }
        src.push_str(&label_source(label, 0.0, 0.0, width_mm, height_mm)?);
    }
    Ok(src)
}

fn label_source(label: &Label, x: f64, y: f64, width: f64, height: f64) -> Result<String> {
    let qr = QrCode::with_error_correction_level(label.tag.as_bytes(), EcLevel::M)
        .map_err(|e| anyhow!("QR-code maken: {e}"))?
        .render::<svg::Color>()
        .min_dimensions(256, 256)
        .build();
    let barcode_height = height * 0.22;
    let barcode_y = height - 2.0 - barcode_height;
    let barcode_width = (width - 8.0).max(1.0);
    // B-023: Code128 set B kent alleen ASCII 32–126; anders alleen de QR (die kan UTF-8).
    let barcode = if label.tag.bytes().all(|b| (32..=126).contains(&b)) {
        let bars = Code128::new(format!("Ɓ{}", label.tag))
            .map_err(|e| anyhow!("Code128 maken: {e}"))?
            .encode();
        let svg = SVG::new(80)
            .xdim(2)
            .xmlns("http://www.w3.org/2000/svg".into())
            .generate(bars)
            .map_err(|e| anyhow!("Code128-SVG maken: {e}"))?;
        format!(
            "#place(top + left, dx: 2mm, dy: {barcode_y:.3}mm, pad(left: 2mm, right: 2mm, image(bytes({}), format: \"svg\", width: {barcode_width:.3}mm, height: {barcode_height:.3}mm, fit: \"stretch\")))\n",
            q(&svg)
        )
    } else {
        String::new()
    };

    let qr_size = (height * 0.55).min(22.0).min((width * 0.35).max(4.0));
    let text_x = 4.0 + qr_size;
    let text_width = (width - text_x - 2.0).max(1.0);
    // B-024: tekstmaten volgen uit de lettergrootte (1 pt ≈ 0,353 mm, regel ≈ 1,25 em),
    // en de tag krimpt tot hij in de breedte past (vet cijfer ≈ 0,55 em) i.p.v. afgekapt te worden.
    let tag_chars = label.tag.chars().count().max(1) as f64;
    let tag_size = (height / 38.1 * 11.0)
        .clamp(7.0, 11.0)
        .min(text_width / (tag_chars * 0.55 * 0.353))
        .max(4.0); // ponytail: lange tag op een piepklein label wordt rechts afgekapt (nooit afgebroken); de QR bevat altijd de volledige tag
    let small_size = (height / 38.1 * 7.0).clamp(5.0, 7.0);
    let tag_h = tag_size * 0.5; // incl. accenten boven hoofdletters (top-edge: bounds)
    let line_h = small_size * 0.45;
    let title_y = (2.0 + qr_size * 0.40).max(2.0 + tag_h);
    let company_y = title_y + line_h;
    let max_chars = (text_width / (small_size * 0.18)).floor().max(3.0) as usize;
    let tag = q(&label.tag);
    let title = ellipsize(&label.title, max_chars);
    let company = ellipsize(&label.company, max_chars);
    Ok(format!(
        concat!(
            "#place(top + left, dx: {x:.3}mm, dy: {y:.3}mm, block(width: {width:.3}mm, height: {height:.3}mm, clip: true)[\n",
            "#place(top + left, dx: 2mm, dy: 2mm, image(bytes({qr}), format: \"svg\", width: {qr_size:.3}mm, height: {qr_size:.3}mm, fit: \"stretch\"))\n",
            "#place(top + left, dx: {text_x:.3}mm, dy: 2mm, block(width: {text_width:.3}mm, height: {tag_h:.3}mm, clip: true)[#box(width: 500mm, text(size: {tag_size:.2}pt, weight: \"bold\", top-edge: \"bounds\", {tag}))])\n",
            "#place(top + left, dx: {text_x:.3}mm, dy: {title_y:.3}mm, block(width: {text_width:.3}mm, height: {line_h:.3}mm, clip: true)[#text(size: {small_size:.2}pt, {title})])\n",
            "#place(top + left, dx: {text_x:.3}mm, dy: {company_y:.3}mm, block(width: {text_width:.3}mm, height: {line_h:.3}mm, clip: true)[#text(size: {small_size:.2}pt, {company})])\n",
            "{barcode}",
            "])\n"
        ),
        x = x,
        y = y,
        width = width,
        height = height,
        qr = q(&qr),
        qr_size = qr_size,
        text_x = text_x,
        text_width = text_width,
        barcode = barcode,
        tag = tag,
        tag_size = tag_size,
        title = q(&title),
        title_y = title_y,
        company = q(&company),
        company_y = company_y,
        small_size = small_size,
        tag_h = tag_h,
        line_h = line_h,
    ))
}

fn ellipsize(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    value
        .chars()
        .take(max.saturating_sub(1))
        .chain(['…'])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(tag: impl Into<String>) -> Label {
        Label {
            tag: tag.into(),
            title: "Dell Latitude".into(),
            company: "Voorbeeld BV".into(),
        }
    }

    fn pages(pdf: &[u8]) -> usize {
        let needle = b"/Type/Page";
        pdf.windows(needle.len() + 1)
            .filter(|w| &w[..needle.len()] == needle && w[needle.len()] != b's')
            .count()
    }

    #[test]
    fn sheet_page_count_and_escaping() {
        assert_eq!(
            pages(&render(&[label("A-00001")], &Layout::Sheet { skip: 0 }).unwrap()),
            1
        );
        let labels: Vec<_> = (0..22).map(|n| label(format!("A-{n:05}"))).collect();
        assert_eq!(
            pages(&render(&labels, &Layout::Sheet { skip: 0 }).unwrap()),
            2
        );
        assert_eq!(
            pages(&render(&labels[..2], &Layout::Sheet { skip: 20 }).unwrap()),
            2
        );
        render(&[label("A-\"#\\")], &Layout::Sheet { skip: 0 }).unwrap();
        // B-023: niet-ASCII-tag → label zonder Code128, geen fout
        render(&[label("R3-Ü#{}é😀")], &Layout::Sheet { skip: 0 }).unwrap();
    }

    #[test]
    fn printer_has_one_page_per_label_and_exact_size() {
        let labels = [label("A-00001"), label("A-00002"), label("A-00003")];
        let pdf = render(
            &labels,
            &Layout::Printer {
                width_mm: 62.0,
                height_mm: 29.0,
            },
        )
        .unwrap();
        assert_eq!(pages(&pdf), 3);
        let text = String::from_utf8_lossy(&pdf);
        assert!(
            text.contains("/MediaBox[0 0 175.7") && text.contains("82.2"),
            "mediabox ontbreekt"
        );

        render(
            &[label("A-00001")],
            &Layout::Printer {
                width_mm: 20.0,
                height_mm: 150.0,
            },
        )
        .unwrap();
    }
}
