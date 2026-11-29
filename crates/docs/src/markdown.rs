//! Markdown-subset met `{{placeholders}}` (SPEC §8.1) -> tussenvorm -> Typst-code of HTML.
//!
//! Veiligheid: de Typst-bron wordt volledig uit vaste constructies opgebouwd (`par`, `text`, `table`, ...).
//! Alle tekst (uit de overeenkomst én uit gebruikersdata) gaat als Typst-stringliteral (`q()`) de bron in,
//! nooit als markup. Placeholders worden pas ná het parsen ingevuld, in tekstknopen, in één doorgang
//! (een waarde met `{{` wordt dus niet opnieuw uitgebreid).
use crate::DocItem;
use anyhow::{Result, anyhow, bail};
use pulldown_cmark::{Event, Options, Parser, Tag};
use std::{collections::BTreeMap, iter::Peekable};

/// Placeholders met een tekstwaarde uit `DocInput::values`.
pub const VALUE_PLACEHOLDERS: &[&str] = &[
    "employee_name",
    "employee_id",
    "department",
    "company_name",
    "location",
    "issue_date",
    "return_date",
    "issuer_name",
    "reference",
    "retention_period",
];
/// Blokplaceholders: alleen op een eigen regel.
pub const BLOCK_PLACEHOLDERS: &[&str] =
    &["items_table", "items_condition_table", "employee_signature"];

#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Strong(Vec<Inline>),
    Emph(Vec<Inline>),
    Code(String),
    Soft,
    Hard,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(u8, Vec<Inline>),
    Para(Vec<Inline>),
    List {
        ordered: bool,
        items: Vec<Vec<Block>>,
    },
    Table {
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Quote(Vec<Block>),
    Rule,
    /// `{{items_table}}` (false) of `{{items_condition_table}}` (true).
    Items {
        with_note: bool,
    },
    Signature,
}

// ---------- parsen ----------

pub fn parse(md: &str) -> Vec<Block> {
    let mut it =
        Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).peekable();
    let blocks = parse_blocks(&mut it);
    blocks.into_iter().map(detect_block_placeholder).collect()
}

fn detect_block_placeholder(b: Block) -> Block {
    match &b {
        Block::Para(inl) => match inl.as_slice() {
            [Inline::Text(t)] => match t.trim() {
                "{{items_table}}" => Block::Items { with_note: false },
                "{{items_condition_table}}" => Block::Items { with_note: true },
                "{{employee_signature}}" => Block::Signature,
                _ => b,
            },
            _ => b,
        },
        Block::Quote(inner) => Block::Quote(
            inner
                .iter()
                .cloned()
                .map(detect_block_placeholder)
                .collect(),
        ),
        Block::List { ordered, items } => Block::List {
            ordered: *ordered,
            items: items
                .iter()
                .map(|i| i.iter().cloned().map(detect_block_placeholder).collect())
                .collect(),
        },
        _ => b,
    }
}

type Ev<'a> = Peekable<Parser<'a>>;

fn push_text(out: &mut Vec<Inline>, s: &str) {
    if let Some(Inline::Text(last)) = out.last_mut() {
        last.push_str(s);
    } else {
        out.push(Inline::Text(s.to_string()));
    }
}

/// Verwerkt één inline-gebeurtenis; false als het geen inline is.
fn inline_event(ev: Event, it: &mut Ev, out: &mut Vec<Inline>) -> bool {
    match ev {
        Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => push_text(out, &t), // ponytail: HTML blijft letterlijke tekst
        Event::Code(c) => out.push(Inline::Code(c.to_string())),
        Event::SoftBreak => out.push(Inline::Soft),
        Event::HardBreak => out.push(Inline::Hard),
        Event::Start(Tag::Emphasis) => out.push(Inline::Emph(parse_inlines(it))),
        Event::Start(Tag::Strong) => out.push(Inline::Strong(parse_inlines(it))),
        // links, doorhalingen en plaatjes: alleen de tekst
        Event::Start(Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }) => {
            for i in parse_inlines(it) {
                match i {
                    Inline::Text(t) => push_text(out, &t),
                    other => out.push(other),
                }
            }
        }
        _ => return false,
    }
    true
}

/// Leest tot en met het bijbehorende `End`.
fn parse_inlines(it: &mut Ev) -> Vec<Inline> {
    let mut out = Vec::new();
    while let Some(ev) = it.next() {
        if matches!(ev, Event::End(_)) {
            break;
        }
        inline_event(ev, it, &mut out);
    }
    out
}

fn flush(pending: &mut Vec<Inline>, out: &mut Vec<Block>) {
    if !pending.is_empty() {
        out.push(Block::Para(std::mem::take(pending)));
    }
}

/// Leest tot en met het `End` van de omsluitende container (of einde document).
fn parse_blocks(it: &mut Ev) -> Vec<Block> {
    let mut out = Vec::new();
    let mut pending = Vec::new(); // losse inline-tekst (strakke lijstitems)
    while let Some(ev) = it.next() {
        match ev {
            Event::End(_) => break,
            Event::Rule => {
                flush(&mut pending, &mut out);
                out.push(Block::Rule);
            }
            Event::Start(tag)
                if !matches!(
                    tag,
                    Tag::Emphasis
                        | Tag::Strong
                        | Tag::Strikethrough
                        | Tag::Link { .. }
                        | Tag::Image { .. }
                ) =>
            {
                flush(&mut pending, &mut out);
                match tag {
                    Tag::Paragraph => out.push(Block::Para(parse_inlines(it))),
                    Tag::Heading { level, .. } => {
                        out.push(Block::Heading(level as u8, parse_inlines(it)))
                    }
                    Tag::BlockQuote(_) => out.push(Block::Quote(parse_blocks(it))),
                    Tag::List(start) => {
                        let mut items = Vec::new();
                        while matches!(it.peek(), Some(Event::Start(Tag::Item))) {
                            it.next();
                            items.push(parse_blocks(it));
                        }
                        it.next(); // End(List)
                        out.push(Block::List {
                            ordered: start.is_some(),
                            items,
                        });
                    }
                    Tag::Table(_) => out.push(parse_table(it)),
                    Tag::CodeBlock(_) | Tag::HtmlBlock => {
                        let mut s = String::new();
                        for ev in it.by_ref() {
                            match ev {
                                Event::End(_) => break,
                                Event::Text(t) | Event::Html(t) => s.push_str(&t),
                                _ => {}
                            }
                        }
                        out.push(Block::Para(vec![Inline::Text(s.trim_end().to_string())]));
                    }
                    _ => out.extend(parse_blocks(it)), // onbekende container: inhoud behouden
                }
            }
            other => {
                inline_event(other, it, &mut pending);
            }
        }
    }
    flush(&mut pending, &mut out);
    out
}

fn parse_table(it: &mut Ev) -> Block {
    let (mut head, mut rows) = (Vec::new(), Vec::new());
    while let Some(ev) = it.next() {
        match ev {
            Event::Start(Tag::TableHead) => head = parse_cells(it),
            Event::Start(Tag::TableRow) => rows.push(parse_cells(it)),
            Event::End(_) => break,
            _ => {}
        }
    }
    Block::Table { head, rows }
}

fn parse_cells(it: &mut Ev) -> Vec<Vec<Inline>> {
    let mut cells = Vec::new();
    while let Some(ev) = it.next() {
        match ev {
            Event::Start(Tag::TableCell) => cells.push(parse_inlines(it)),
            Event::End(_) => break,
            _ => {}
        }
    }
    cells
}

// ---------- placeholders ----------

/// Alle `{{...}}` in de ruwe tekst die niet bekend zijn (ook een `{{` zonder sluiting).
pub fn unknown_placeholders(template: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = template;
    while let Some(i) = rest.find("{{") {
        let after = &rest[i + 2..];
        let (name, next) = match after.find("}}") {
            Some(j) => (after[..j].trim().to_string(), &after[j + 2..]),
            None => ("{{".to_string(), ""),
        };
        let known = VALUE_PLACEHOLDERS.contains(&name.as_str())
            || BLOCK_PLACEHOLDERS.contains(&name.as_str());
        if !known && !out.contains(&name) {
            out.push(name);
        }
        rest = next;
    }
    out
}

pub struct Ctx<'a> {
    pub values: &'a BTreeMap<String, String>,
    pub items: &'a [DocItem],
    pub texts: &'a BTreeMap<String, String>,
    pub signature: bool,
}

impl Ctx<'_> {
    /// Vult placeholders in één tekstknoop (één doorgang).
    fn expand(&self, s: &str) -> Result<String> {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find("{{") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let Some(j) = after.find("}}") else {
                bail!("onbekende placeholder: '{{{{' zonder sluiting")
            };
            let name = after[..j].trim();
            if BLOCK_PLACEHOLDERS.contains(&name) {
                bail!("blokplaceholder {{{{{name}}}}} hoort alleen op een eigen regel");
            }
            if !VALUE_PLACEHOLDERS.contains(&name) {
                bail!("onbekende placeholder: {{{{{name}}}}}");
            }
            let v = self
                .values
                .get(name)
                .ok_or_else(|| anyhow!("waarde voor placeholder {{{{{name}}}}} ontbreekt"))?;
            out.push_str(v);
            rest = &after[j + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn text(&self, key: &str) -> String {
        self.texts
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    /// Kolomkoppen + rijen van de itemtabel.
    fn item_table(&self, with_note: bool) -> (Vec<String>, Vec<Vec<String>>, Vec<String>) {
        let mut head = vec![
            self.text("pdf.col_type"),
            self.text("pdf.col_brand_model"),
            self.text("pdf.col_serial"),
            self.text("pdf.col_tag"),
            self.text("pdf.col_condition"),
        ];
        if with_note {
            head.push(self.text("pdf.col_note"));
        }
        let rows = self
            .items
            .iter()
            .map(|i| {
                let mut r = vec![
                    i.type_name.clone(),
                    i.brand_model.clone(),
                    i.serial_number.clone(),
                    i.asset_tag.clone(),
                    i.condition.clone(),
                ];
                if with_note {
                    r.push(i.note.clone());
                }
                r
            })
            .collect();
        (head, rows, self.items.iter().map(|i| i.extra.clone()).collect())
    }
}

// ---------- Typst ----------

/// Typst-stringliteral. Ontsnapt `\`, `"` en stuurtekens zodat data nooit markup of code kan worden.
pub fn q(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c.is_control() => o.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Breekmogelijkheid (zero-width space) in lange woorden zonder spatie, zodat een serienummer niet over de cel loopt.
fn breakable(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut run = 0;
    for c in s.chars() {
        if c.is_whitespace() {
            run = 0;
        } else {
            run += 1;
            if run > 12 {
                out.push('\u{200B}');
                run = 1;
            }
        }
        out.push(c);
    }
    out
}

fn inl_typst(inl: &[Inline], ctx: &Ctx) -> Result<String> {
    if inl.is_empty() {
        return Ok("[]".into());
    }
    let mut s = String::from("{ ");
    for i in inl {
        match i {
            Inline::Text(t) => s.push_str(&format!("text({}); ", q(&ctx.expand(t)?))),
            Inline::Strong(x) => s.push_str(&format!("strong({}); ", inl_typst(x, ctx)?)),
            Inline::Emph(x) => s.push_str(&format!("emph({}); ", inl_typst(x, ctx)?)),
            Inline::Code(c) => s.push_str(&format!("raw({}); ", q(c))),
            Inline::Soft => s.push_str("text(\" \"); "),
            Inline::Hard => s.push_str("linebreak(); "),
        }
    }
    s.push('}');
    Ok(s)
}

fn plain(inl: &[Inline], ctx: &Ctx) -> Result<String> {
    let mut s = String::new();
    for i in inl {
        match i {
            Inline::Text(t) => s.push_str(&ctx.expand(t)?),
            Inline::Strong(x) | Inline::Emph(x) => s.push_str(&plain(x, ctx)?),
            Inline::Code(c) => s.push_str(c),
            Inline::Soft | Inline::Hard => s.push(' '),
        }
    }
    Ok(s)
}

fn is_blank(cells: &[Vec<Inline>]) -> bool {
    cells.iter().all(|c| {
        c.iter()
            .all(|i| matches!(i, Inline::Text(t) if t.trim().is_empty()))
    })
}

const GRID: &str = "0.5pt + luma(150)";

fn table_typst(cols: &str, head: Option<Vec<String>>, rows: Vec<Vec<String>>, kv: bool) -> String {
    let stroke = if kv {
        "(x: none, y: 0.4pt + luma(200))"
    } else {
        GRID
    };
    let mut s = format!("table(columns: {cols}, inset: 5pt, stroke: {stroke}, ");
    if let Some(h) = head {
        s.push_str("table.header(");
        for c in h {
            s.push_str(&format!("table.cell(fill: luma(235), strong({c})), "));
        }
        s.push_str("), ");
    }
    for r in rows {
        for (i, c) in r.into_iter().enumerate() {
            s.push_str(&if kv && i == 0 {
                format!("strong({c}), ")
            } else {
                format!("{c}, ")
            });
        }
    }
    s.push(')');
    s
}

fn block_typst(b: &Block, ctx: &Ctx, out: &mut String) -> Result<()> {
    match b {
        Block::Heading(l, inl) => {
            out.push_str(&format!("heading(level: {l}, {})\n", inl_typst(inl, ctx)?));
        }
        Block::Para(inl) => {
            out.push_str(&format!("par({})\n", inl_typst(inl, ctx)?));
        }
        Block::List { ordered, items } => {
            out.push_str(if *ordered { "enum(" } else { "list(" });
            for it in items {
                out.push_str("{ ");
                blocks_typst(it, ctx, out)?;
                out.push_str("}, ");
            }
            out.push_str(")\n");
        }
        Block::Table { head, rows } => {
            let n = head
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                .max(1);
            let cell =
                |c: Option<&Vec<Inline>>| inl_typst(c.map(Vec::as_slice).unwrap_or(&[]), ctx);
            let kv = is_blank(head);
            let mut hs = Vec::new();
            for i in 0..n {
                hs.push(cell(head.get(i))?);
            }
            let mut rs = Vec::new();
            for r in rows {
                rs.push((0..n).map(|i| cell(r.get(i))).collect::<Result<Vec<_>>>()?);
            }
            let cols = if kv {
                "(auto, 1fr)".to_string()
            } else {
                format!("({})", vec!["1fr"; n].join(", "))
            };
            let cols = if kv && n != 2 {
                format!("({})", vec!["1fr"; n].join(", "))
            } else {
                cols
            };
            out.push_str(&table_typst(&cols, (!kv).then_some(hs), rs, kv));
            out.push('\n');
        }
        Block::Quote(inner) => {
            out.push_str("block(inset: (left: 4mm), stroke: (left: 1.5pt + luma(180)), { ");
            blocks_typst(inner, ctx, out)?;
            out.push_str("})\n");
        }
        Block::Rule => out.push_str("line(length: 100%, stroke: 0.5pt + luma(180))\n"),
        Block::Items { with_note } => {
            let (head, rows, extra) = ctx.item_table(*with_note);
            let cols = if *with_note {
                "(0.9fr, 1.5fr, 1.5fr, 1fr, 0.9fr, 1.4fr)"
            } else {
                "(1fr, 1.7fr, 1.7fr, 1.1fr, 1fr)"
            };
            let cell = |s: &str| format!("text({})", q(&breakable(s)));
            let h = head.iter().map(|s| format!("text({})", q(s))).collect();
            let n = head.len();
            let r = rows
                .iter()
                .zip(&extra)
                .map(|(r, x)| {
                    let mut v: Vec<String> = r.iter().map(|c| cell(c)).collect();
                    // B-005: eigen velden als extra regel over de volle breedte onder het item.
                    if !x.is_empty() {
                        v.push(format!(
                            "table.cell(colspan: {n}, text(size: 8.5pt, fill: luma(80), {}))",
                            q(&breakable(x))
                        ));
                    }
                    v
                })
                .collect();
            out.push_str(&table_typst(cols, Some(h), r, false));
            out.push('\n');
        }
        Block::Signature => {
            // Blok dat niet over een paginagrens breekt: handtekening (of lege ruimte) boven een lijn.
            let top = if ctx.signature {
                "image(\"signature.png\", width: 50mm)"
            } else {
                "v(16mm)"
            };
            out.push_str(&format!(
                "block(breakable: false, {{ {top}; v(1mm); line(length: 70mm, stroke: 0.5pt) }})\n"
            ));
        }
    }
    Ok(())
}

fn blocks_typst(blocks: &[Block], ctx: &Ctx, out: &mut String) -> Result<()> {
    // B-004: de handtekeningsectie (korte kopregels + laatste alinea ervoor, de handtekening zelf en de korte
    // regels erna, zoals "Uitgegeven door / Naam / Datum") staat in één niet-afbreekbaar blok.
    let Some(s) = blocks.iter().position(|b| matches!(b, Block::Signature)) else {
        for b in blocks {
            block_typst(b, ctx, out)?;
        }
        return Ok(());
    };
    let short = |b: &Block| matches!(b, Block::Para(inl) if inl.iter().map(inline_len).sum::<usize>() < 80);
    let mut from = s;
    while from > 0 && s - from < 4 && short(&blocks[from - 1]) {
        from -= 1;
    }
    if from > 0 && matches!(blocks[from - 1], Block::Para(_)) {
        from -= 1; // de laatste alinea tekst erboven
    }
    let mut to = s + 1;
    while to < blocks.len() && to - s <= 6 && short(&blocks[to]) {
        to += 1;
    }
    for b in &blocks[..from] {
        block_typst(b, ctx, out)?;
    }
    out.push_str("block(breakable: false, {\n");
    for b in &blocks[from..to] {
        block_typst(b, ctx, out)?;
    }
    out.push_str("})\n");
    for b in &blocks[to..] {
        block_typst(b, ctx, out)?;
    }
    Ok(())
}

fn inline_len(i: &Inline) -> usize {
    match i {
        Inline::Text(t) | Inline::Code(t) => t.chars().count(),
        Inline::Strong(x) | Inline::Emph(x) => x.iter().map(inline_len).sum(),
        Inline::Soft | Inline::Hard => 1,
    }
}

/// Volledige Typst-bron. `letterhead_first`: marge boven afgestemd op briefpapier; zonder briefpapier kleiner.
pub fn to_typst(blocks: &[Block], ctx: &Ctx, letterhead_first: bool) -> Result<String> {
    // ponytail: één topmarge voor alle pagina's (zie PoC); aparte marge voor vervolgpapier kan later.
    let top = if letterhead_first { 45 } else { 25 };
    let reference = ctx.values.get("reference").cloned().unwrap_or_default();
    let title = match blocks.iter().find_map(|b| {
        if let Block::Heading(_, i) = b {
            Some(i)
        } else {
            None
        }
    }) {
        Some(i) => plain(i, ctx)?,
        None => String::new(),
    };
    let mut body = String::new();
    blocks_typst(blocks, ctx, &mut body)?;
    Ok(format!(
        r#"#set document(title: {title})
#set page(paper: "a4", margin: (top: {top}mm, bottom: 25mm, x: 25mm),
  footer: context {{
    let n = counter(page).get().first()
    let t = counter(page).final().first()
    grid(columns: (1fr, auto), text(size: 8pt, fill: luma(110), {reference}), text(size: 8pt, fill: luma(110), str(n) + " / " + str(t)))
  }})
#set text(font: ("Libertinus Serif", "Noto Emoji"), size: 10.5pt)
#set par(justify: false, leading: 0.62em, spacing: 0.9em)
#set table.cell(breakable: false)
#show table: set text(size: 9pt)
#show heading.where(level: 1): set text(size: 18pt)
#show heading.where(level: 2): set text(size: 12.5pt)
#show heading.where(level: 3): set text(size: 11pt)
#show heading: set block(above: 1.4em, below: 0.7em)
#set list(indent: 1em)
#set enum(indent: 1em)
#{{
{body}}}
"#,
        title = q(&title),
        reference = q(&reference),
    ))
}

// ---------- HTML ----------

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn inl_html(inl: &[Inline], ctx: &Ctx) -> Result<String> {
    let mut s = String::new();
    for i in inl {
        match i {
            Inline::Text(t) => s.push_str(&esc(&ctx.expand(t)?)),
            Inline::Strong(x) => s.push_str(&format!("<strong>{}</strong>", inl_html(x, ctx)?)),
            Inline::Emph(x) => s.push_str(&format!("<em>{}</em>", inl_html(x, ctx)?)),
            Inline::Code(c) => s.push_str(&format!("<code>{}</code>", esc(c))),
            Inline::Soft => s.push(' '),
            Inline::Hard => s.push_str("<br>"),
        }
    }
    Ok(s)
}

fn block_html(b: &Block, ctx: &Ctx, out: &mut String) -> Result<()> {
    match b {
        Block::Heading(l, inl) => out.push_str(&format!("<h{l}>{}</h{l}>\n", inl_html(inl, ctx)?)),
        Block::Para(inl) => out.push_str(&format!("<p>{}</p>\n", inl_html(inl, ctx)?)),
        Block::List { ordered, items } => {
            let tag = if *ordered { "ol" } else { "ul" };
            out.push_str(&format!("<{tag}>\n"));
            for it in items {
                out.push_str("<li>");
                blocks_html(it, ctx, out)?;
                out.push_str("</li>\n");
            }
            out.push_str(&format!("</{tag}>\n"));
        }
        Block::Table { head, rows } => {
            out.push_str("<table>\n");
            if !is_blank(head) {
                out.push_str("<thead><tr>");
                for c in head {
                    out.push_str(&format!("<th>{}</th>", inl_html(c, ctx)?));
                }
                out.push_str("</tr></thead>\n");
            }
            out.push_str("<tbody>\n");
            for r in rows {
                out.push_str("<tr>");
                for c in r {
                    out.push_str(&format!("<td>{}</td>", inl_html(c, ctx)?));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</tbody></table>\n");
        }
        Block::Quote(inner) => {
            out.push_str("<blockquote>\n");
            blocks_html(inner, ctx, out)?;
            out.push_str("</blockquote>\n");
        }
        Block::Rule => out.push_str("<hr>\n"),
        Block::Items { with_note } => {
            let (head, rows, extra) = ctx.item_table(*with_note);
            let n = head.len();
            out.push_str("<table class=\"items\">\n<thead><tr>");
            for h in head {
                out.push_str(&format!("<th>{}</th>", esc(&h)));
            }
            out.push_str("</tr></thead>\n<tbody>\n");
            for (r, x) in rows.into_iter().zip(extra) {
                out.push_str("<tr>");
                for c in r {
                    out.push_str(&format!("<td>{}</td>", esc(&c)));
                }
                out.push_str("</tr>\n");
                if !x.is_empty() {
                    out.push_str(&format!(
                        "<tr class=\"item-extra\"><td colspan=\"{}\">{}</td></tr>\n",
                        n,
                        esc(&x)
                    ));
                }
            }
            out.push_str("</tbody></table>\n");
        }
        Block::Signature => out.push_str("<div class=\"signature-space\"></div>\n"),
    }
    Ok(())
}

fn blocks_html(blocks: &[Block], ctx: &Ctx, out: &mut String) -> Result<()> {
    blocks.iter().try_for_each(|b| block_html(b, ctx, out))
}

pub fn to_html(blocks: &[Block], ctx: &Ctx) -> Result<String> {
    let mut out = String::new();
    blocks_html(blocks, ctx, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(
        v: &'a BTreeMap<String, String>,
        t: &'a BTreeMap<String, String>,
        items: &'a [DocItem],
    ) -> Ctx<'a> {
        Ctx {
            values: v,
            items,
            texts: t,
            signature: false,
        }
    }

    #[test]
    fn q_escapes_everything_dangerous() {
        assert_eq!(q(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(q("x\ny"), "\"x\\ny\"");
        assert_eq!(q("#show: x => []"), "\"#show: x => []\"");
    }

    #[test]
    fn unknown_placeholders_found_once() {
        let u = unknown_placeholders(
            "{{employee_name}} {{foo}} {{ foo }} {{items_table}} {{bar baz}} {{open",
        );
        assert_eq!(u, vec!["foo", "bar baz", "{{"]);
    }

    #[test]
    fn placeholders_fill_in_text_nodes_not_markup() {
        let mut v = BTreeMap::new();
        v.insert(
            "employee_name".to_string(),
            "**x** # {{company_name}} \"q\" \\".to_string(),
        );
        let t = BTreeMap::new();
        let blocks = parse("Hello *{{employee_name}}*");
        let c = ctx(&v, &t, &[]);
        let html = to_html(&blocks, &c).unwrap();
        // Waarde wordt niet opnieuw uitgebreid en niet als Markdown geïnterpreteerd.
        assert!(
            html.contains("<em>**x** # {{company_name}} &quot;q&quot; \\</em>"),
            "{html}"
        );
        let typ = to_typst(&blocks, &c, false).unwrap();
        assert!(
            typ.contains(r#"text("**x** # {{company_name}} \"q\" \\")"#),
            "{typ}"
        );
    }

    #[test]
    fn unknown_or_misplaced_placeholder_fails() {
        let v = BTreeMap::new();
        let t = BTreeMap::new();
        let c = ctx(&v, &t, &[]);
        assert!(to_html(&parse("hi {{nope}}"), &c).is_err());
        assert!(to_html(&parse("hi {{employee_name}}"), &c).is_err()); // waarde ontbreekt
        assert!(to_html(&parse("text {{items_table}} text"), &c).is_err());
        assert!(to_html(&parse("{{items_table}}"), &c).is_ok());
    }

    #[test]
    fn parses_subset() {
        let md = "# T\n\n| | |\n|---|---|\n| A | {{reference}} |\n\n- one\n- **two**\n\n1. x\n\n> q\n\n{{employee_signature}}\n";
        let b = parse(md);
        assert!(matches!(b[0], Block::Heading(1, _)));
        assert!(matches!(b[1], Block::Table { .. }));
        assert!(matches!(b[2], Block::List { ordered: false, .. }));
        assert!(matches!(b[3], Block::List { ordered: true, .. }));
        assert!(matches!(b[4], Block::Quote(_)));
        assert_eq!(b[5], Block::Signature);
    }
}
