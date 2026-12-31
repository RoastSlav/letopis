//! What a page says about itself: title, description, price, brand, specs and readable
//! text, from Open Graph, microdata and JSON-LD.

use letopis_core::web_page::{MAX_PAGE_TEXT_CHARS, Page, Price};
use scraper::{Html, Selector};
use serde_json::Value;

/// Extracts everything the page states, from raw HTML. Pure: no network, no side effects.
pub fn extract(url: &str, final_url: &str, html: &str) -> Page {
    let doc = Html::parse_document(html);
    let ld = json_ld(&doc);
    Page {
        url: url.to_string(),
        final_url: final_url.to_string(),
        title: title(&doc, &ld),
        description: description(&doc, &ld),
        site: meta(&doc, &["og:site_name"]),
        price: price(&doc, &ld),
        brand: ld.brand,
        specs: ld.specs,
        text: readable_text(&doc),
    }
}

/// Collapses every whitespace run to a single space and trims the ends.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The content of the first `<meta>` with one of `names` (property or name attribute),
/// whitespace collapsed; empty content counts as missing.
fn meta(doc: &Html, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        ["property", "name"].iter().find_map(|attr| {
            let selector = Selector::parse(&format!("meta[{attr}=\"{name}\"]")).ok()?;
            doc.select(&selector).find_map(|el| {
                let content = collapse(el.attr("content")?);
                (!content.is_empty()).then_some(content)
            })
        })
    })
}

/// The page title: Open Graph, then `<title>`, then JSON-LD `name`.
fn title(doc: &Html, ld: &LdData) -> Option<String> {
    if let Some(found) = meta(doc, &["og:title", "twitter:title"]) {
        return Some(found);
    }
    if let Some(found) = Selector::parse("title")
        .ok()
        .and_then(|selector| doc.select(&selector).next())
        .map(|el| collapse(&el.text().collect::<Vec<_>>().join(" ")))
        .filter(|found| !found.is_empty())
    {
        return Some(found);
    }
    ld.title.clone()
}

/// The page description: Open Graph and meta first, then JSON-LD (already capped at 600).
fn description(doc: &Html, ld: &LdData) -> Option<String> {
    meta(
        doc,
        &["og:description", "description", "twitter:description"],
    )
    .or_else(|| ld.description.clone())
}

/// The page price: product meta, then `itemprop="price"` microdata, then JSON-LD offers.
fn price(doc: &Html, ld: &LdData) -> Option<Price> {
    if let Some(amount) =
        meta(doc, &["product:price:amount", "og:price:amount"]).or_else(|| itemprop_price(doc))
    {
        let currency = meta(doc, &["product:price:currency", "og:price:currency"]);
        return Some(Price { amount, currency });
    }
    ld.price.clone()
}

/// The first `itemprop="price"` element: its `content` attribute, else its text.
fn itemprop_price(doc: &Html) -> Option<String> {
    let selector = Selector::parse("[itemprop=\"price\"]").ok()?;
    let el = doc.select(&selector).next()?;
    let amount = el
        .attr("content")
        .map(str::trim)
        .filter(|found| !found.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let text = collapse(&el.text().collect::<Vec<_>>().join(" "));
            (!text.is_empty()).then_some(text)
        })?;
    Some(amount)
}

/// What the JSON-LD scripts on a page said. First value found wins.
#[derive(Default)]
struct LdData {
    title: Option<String>,
    description: Option<String>,
    price: Option<Price>,
    brand: Option<String>,
    specs: Option<String>,
}

/// JSON-LD node types whose fields Letopis reads.
const LD_TYPES: [&str; 9] = [
    "Product",
    "Offer",
    "Event",
    "Article",
    "NewsArticle",
    "BlogPosting",
    "Recipe",
    "Book",
    "SoftwareApplication",
];

/// Walks every `<script type="application/ld+json">` on the page and fills in what the
/// nodes state. Bad JSON is skipped.
fn json_ld(doc: &Html) -> LdData {
    let mut out = LdData::default();
    let Some(selector) = Selector::parse("script").ok() else {
        return out;
    };
    for el in doc.select(&selector) {
        let is_ld = el
            .attr("type")
            .is_some_and(|kind| kind.to_ascii_lowercase().contains("ld+json"));
        if !is_ld {
            continue;
        }
        let raw: String = el.text().collect();
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue; // Bad JSON: skip this script, keep the rest.
        };
        let mut nodes = Vec::new();
        collect_nodes(&parsed, &mut nodes);
        for node in nodes {
            if is_interesting(node) {
                fill(&mut out, node);
            }
        }
    }
    out
}

/// Every object node in a JSON-LD document, in order, walking arrays and `@graph`.
fn collect_nodes<'a>(value: &'a Value, out: &mut Vec<&'a Value>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_nodes(item, out);
            }
        }
        Value::Object(map) => {
            out.push(value);
            if let Some(graph) = map.get("@graph") {
                collect_nodes(graph, out);
            }
        }
        _ => {}
    }
}

/// Whether a JSON-LD node is one of the types whose fields Letopis reads.
fn is_interesting(node: &Value) -> bool {
    match node.get("@type") {
        Some(Value::String(kind)) => LD_TYPES.contains(&kind.as_str()),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .any(|kind| kind.as_str().is_some_and(|name| LD_TYPES.contains(&name))),
        _ => false,
    }
}

/// Fills `out` from one JSON-LD node; fields already found are left alone.
fn fill(out: &mut LdData, node: &Value) {
    if out.title.is_none() {
        out.title = node
            .get("name")
            .and_then(Value::as_str)
            .map(collapse)
            .filter(|found| !found.is_empty());
    }
    if out.description.is_none() {
        out.description = node
            .get("description")
            .and_then(Value::as_str)
            .map(|found| collapse(found).chars().take(600).collect());
    }
    if out.brand.is_none() {
        out.brand = match node.get("brand") {
            Some(Value::Object(brand)) => brand
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|found| !found.is_empty())
                .map(str::to_string),
            Some(Value::String(brand)) => {
                let trimmed = brand.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        };
    }
    if out.price.is_none() {
        out.price = offer_price(node);
    }
    if out.specs.is_none() {
        out.specs = specs(node);
    }
}

/// `price` or `lowPrice` plus `priceCurrency` from the node's first usable offer.
fn offer_price(node: &Value) -> Option<Price> {
    let offers = match node.get("offers") {
        Some(Value::Array(items)) => items.iter().collect::<Vec<_>>(),
        Some(single @ Value::Object(_)) => vec![single],
        _ => Vec::new(),
    };
    for offer in offers {
        let Some(map) = offer.as_object() else {
            continue;
        };
        let amount = match map.get("price").or_else(|| map.get("lowPrice")) {
            Some(Value::String(found)) => found.trim().to_string(),
            Some(Value::Number(found)) => found.to_string(),
            _ => continue, // No usable price on this offer.
        };
        if amount.is_empty() {
            continue;
        }
        let currency = map
            .get("priceCurrency")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|found| !found.is_empty())
            .map(str::to_string);
        return Some(Price { amount, currency });
    }
    None
}

/// `additionalProperty[*].name/value` pairs, first 20, joined with `; `, capped at 800.
fn specs(node: &Value) -> Option<String> {
    let Some(Value::Array(props)) = node.get("additionalProperty") else {
        return None;
    };
    let mut pairs: Vec<String> = Vec::new();
    for prop in props.iter().take(20) {
        let Some(map) = prop.as_object() else {
            continue;
        };
        let Some(name) = map
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        let value = match map.get("value") {
            Some(Value::String(found)) => found.clone(),
            Some(Value::Number(found)) => found.to_string(),
            Some(Value::Bool(found)) => found.to_string(),
            _ => continue, // Missing or null value: the pair is skipped.
        };
        pairs.push(format!("{name}: {value}"));
    }
    (!pairs.is_empty()).then(|| pairs.join("; ").chars().take(800).collect())
}

/// Tags whose text never counts as readable page text.
const SKIP_TAGS: [&str; 9] = [
    "script", "style", "noscript", "svg", "iframe", "nav", "header", "footer", "aside",
];

/// The text a `<main>` or `<article>` must have before it is preferred over `<body>`.
const MIN_ROOT_TEXT: usize = 120;

/// Readable text: the main/article body when it has enough text, else the body. Lines
/// are whitespace-collapsed, empty and duplicate lines dropped, cut at the cap.
fn readable_text(doc: &Html) -> Option<String> {
    let root = text_root(doc);
    let mut pieces = Vec::new();
    collect_text(root, &mut pieces);

    let mut seen = std::collections::HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut total = 0usize;
    'outer: for piece in &pieces {
        for raw_line in piece.split('\n') {
            let line = collapse(raw_line);
            if line.is_empty() || !seen.insert(line.clone()) {
                continue;
            }
            total += line.chars().count() + 1;
            lines.push(line);
            if total >= MAX_PAGE_TEXT_CHARS {
                break 'outer;
            }
        }
    }
    let text = lines
        .join("\n")
        .chars()
        .take(MAX_PAGE_TEXT_CHARS)
        .collect::<String>();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The element readable text comes from: `main` or `article` when it has enough text,
/// else `body`, else the whole document.
fn text_root(doc: &Html) -> scraper::ElementRef<'_> {
    let candidate = ["main", "article"].iter().find_map(|tag| {
        Selector::parse(tag)
            .ok()
            .and_then(|selector| doc.select(&selector).next())
    });
    if let Some(el) = candidate
        && enough_text(el)
    {
        return el;
    }
    Selector::parse("body")
        .ok()
        .and_then(|selector| doc.select(&selector).next())
        .unwrap_or_else(|| doc.root_element())
}

/// Whether an element holds at least [`MIN_ROOT_TEXT`] characters of readable text.
fn enough_text(el: scraper::ElementRef<'_>) -> bool {
    let mut pieces = Vec::new();
    collect_text(el, &mut pieces);
    let chars: usize = pieces
        .iter()
        .flat_map(|piece| piece.split('\n'))
        .map(|line| collapse(line).chars().count() + 1)
        .sum();
    chars >= MIN_ROOT_TEXT
}

/// Collects the text of every descendant that is not under a skipped tag, in document
/// order. An explicit stack keeps deeply nested pages from overflowing the call stack.
fn collect_text(root: scraper::ElementRef<'_>, out: &mut Vec<String>) {
    let mut stack = vec![root];
    while let Some(el) = stack.pop() {
        if SKIP_TAGS.contains(&el.value().name()) {
            continue; // The whole subtree is skipped: never pushed into.
        }
        let mut children: Vec<scraper::ElementRef<'_>> = Vec::new();
        for child in el.children() {
            match child.value() {
                scraper::Node::Element(_) => {
                    if let Some(child_el) = scraper::ElementRef::wrap(child) {
                        children.push(child_el);
                    }
                }
                scraper::Node::Text(text) => out.push(text.to_string()),
                _ => {} // Comments, doctypes and processing instructions: no text.
            }
        }
        stack.extend(children.into_iter().rev()); // Reverse: document order out of a stack.
    }
}
