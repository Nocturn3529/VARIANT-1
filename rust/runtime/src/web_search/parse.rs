use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use percent_encoding::percent_decode_str;
use scraper::{Html, Selector};
use std::collections::HashMap;

pub(super) fn readable(body: &str) -> String {
    let html = Html::parse_document(body);
    let mut stack = vec![(*html.root_element(), false, false)];
    let mut all = String::new();
    let mut preferred = String::new();
    while let Some((node, inside, close)) = stack.pop() {
        let mut selected = inside;
        if let Some(element) = node.value().as_element() {
            let name = element.name();
            if matches!(name, "script" | "style" | "template" | "svg") {
                continue;
            }
            selected |= matches!(name, "main" | "article");
            if matches!(
                name,
                "address"
                    | "article"
                    | "aside"
                    | "blockquote"
                    | "br"
                    | "div"
                    | "dl"
                    | "dt"
                    | "dd"
                    | "figcaption"
                    | "figure"
                    | "footer"
                    | "form"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "header"
                    | "hr"
                    | "li"
                    | "main"
                    | "nav"
                    | "ol"
                    | "p"
                    | "pre"
                    | "section"
                    | "table"
                    | "tbody"
                    | "td"
                    | "tfoot"
                    | "th"
                    | "thead"
                    | "tr"
                    | "ul"
            ) {
                all.push('\n');
                if selected {
                    preferred.push('\n');
                }
                if !close {
                    stack.push((node, selected, true));
                }
            }
        } else if let Some(text) = node.value().as_text() {
            all.push_str(text);
            if selected {
                preferred.push_str(text);
            }
        }
        if !close {
            stack.extend(node.children().rev().map(|child| (child, selected, false)));
        }
    }
    let text = if preferred.trim().is_empty() {
        all
    } else {
        preferred
    };
    let mut out = String::new();
    let mut blank = false;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank = true;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank { "\n\n" } else { "\n" });
        }
        blank = false;
        out.push_str(&line);
    }
    out
}

fn redirected(url: &Url, keys: &[&str]) -> Option<String> {
    let value = keys.iter().find_map(|key| {
        url.query_pairs()
            .find(|(k, v)| k == *key && !v.is_empty())
            .map(|(_, v)| v.into_owned())
    })?;
    Some(
        percent_decode_str(&value)
            .decode_utf8()
            .ok()?
            .trim()
            .to_owned(),
    )
}

pub(super) fn normalize(link: &str) -> Option<Url> {
    let link = link.trim();
    let mut url = if link.starts_with("//") {
        http::valid_url(&format!("https:{link}"))?
    } else {
        http::valid_url(link)?
    };
    let host = url.host_str()?;
    if (host == "duckduckgo.com" || host.ends_with(".duckduckgo.com"))
        && (url.path().contains("/l/") || url.path() == "/l")
    {
        let decoded = redirected(&url, &["uddg", "u"])?;
        url = http::valid_url(&decoded)?;
    }
    let host = url.host_str()?;
    if (host == "bing.com" || host.ends_with(".bing.com")) && url.path().contains("/ck/a") {
        let mut decoded = redirected(&url, &["u", "r"])?;
        if let Some(data) = decoded.strip_prefix("a1") {
            decoded =
                String::from_utf8(URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')).ok()?).ok()?;
        }
        url = http::valid_url(&decoded)?;
    }
    url.set_fragment(None);
    Some(url)
}

fn key(url: &Url) -> String {
    let mut filtered = url
        .query_pairs()
        .filter(|(key, _)| {
            let lower = key.to_ascii_lowercase();
            !lower.starts_with("utm_")
                && !matches!(
                    lower.as_str(),
                    "fbclid"
                        | "gclid"
                        | "msclkid"
                        | "dclid"
                        | "yclid"
                        | "mc_cid"
                        | "mc_eid"
                        | "ved"
                        | "ei"
                        | "sa"
                        | "sourceid"
                )
        })
        .collect::<Vec<_>>();
    filtered.sort_unstable();
    let mut canonical = url.clone();
    canonical.set_query(None);
    if !filtered.is_empty() {
        canonical.query_pairs_mut().extend_pairs(filtered);
    }
    let path = url.path().trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    let host = url.host_str().unwrap_or_default();
    let port = url.port().map_or_else(String::new, |n| format!(":{n}"));
    let query = canonical
        .query()
        .map_or_else(String::new, |v| format!("?{v}"));
    format!("{host}{port}{path}{query}")
}

pub(super) fn ddg(body: &str, limit: usize) -> Result<Vec<Row>, http::Failure> {
    let html = Html::parse_document(body);
    let selector = Selector::parse("a.result__a, .result__snippet").expect("constant DDG selector");
    let mut rows = Vec::<Row>::new();
    let mut pending = None;
    for node in html.select(&selector) {
        if node.value().classes().any(|s| s == "result__a") {
            if rows.len() == limit {
                break;
            }
            pending = None;
            let title = clip(&node.text().collect::<Vec<_>>().join(" "), 500);
            if title.is_empty() {
                continue;
            }
            let Some(url) = node.attr("href").and_then(normalize) else {
                continue;
            };
            pending = Some(rows.len());
            rows.push(Row {
                title,
                url: url.into(),
                snippet: String::new(),
                engines: Vec::new(),
            });
        } else if let Some(index) = pending.take() {
            rows[index].snippet = clip(&node.text().collect::<Vec<_>>().join(" "), 400);
        }
    }
    if rows.is_empty() {
        let lower = body.to_ascii_lowercase();
        if body.len() < 200
            || [
                "captcha",
                "unusual traffic",
                "verify you are human",
                "access denied",
                "automated queries",
                "challenge-form",
                "cf-chl-",
            ]
            .iter()
            .any(|s| lower.contains(s))
        {
            return Err(http::Failure::new(
                "blocked",
                "ddg returned a blocked/challenge page",
                false,
            ));
        }
        if ![
            "no results found",
            "did not match any results",
            "b_no",
            "result--no-result",
        ]
        .iter()
        .any(|s| lower.contains(s))
        {
            return Err(http::Failure::new(
                "parse_drift",
                "ddg returned HTML but no recognized result markup",
                false,
            ));
        }
    }
    Ok(rows)
}

pub(super) fn bing(body: &str, limit: usize) -> Result<Vec<Row>, http::Failure> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 100_000,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(body, options).map_err(|_| {
        http::Failure::new("invalid_response", "bing returned invalid RSS XML", false)
    })?;
    if !document
        .root_element()
        .tag_name()
        .name()
        .eq_ignore_ascii_case("rss")
    {
        return Err(http::Failure::new(
            "invalid_response",
            "bing returned a non-RSS response",
            false,
        ));
    }
    let mut rows = Vec::new();
    for item in document
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("item"))
    {
        let field = |name: &str| {
            item.children()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(name))
                .map(|n| {
                    n.descendants()
                        .filter(|n| n.is_text())
                        .filter_map(|n| n.text())
                        .collect::<String>()
                })
                .unwrap_or_default()
        };
        let Some(url) = normalize(&field("link")) else {
            continue;
        };
        let title = clip(&readable(&field("title")), 500);
        if title.is_empty() {
            continue;
        }
        let snippet = clip(&readable(&field("description")), 400);
        rows.push(Row {
            title,
            url: url.into(),
            snippet,
            engines: Vec::new(),
        });
        if rows.len() >= limit {
            break;
        }
    }
    Ok(rows)
}

struct Ranked {
    row: Row,
    score: f64,
    rank: usize,
    engine: usize,
    sequence: usize,
    host: String,
}

pub(super) fn fuse(batches: Vec<(&str, Vec<Row>)>, limit: usize) -> Vec<Row> {
    let mut records = HashMap::new();
    for (engine, (name, batch)) in batches.into_iter().enumerate() {
        for (index, mut row) in batch.into_iter().enumerate() {
            let Some(url) = normalize(&row.url) else {
                continue;
            };
            let rank = index + 1;
            let sequence = records.len();
            let host = url.host_str().unwrap_or_default().to_owned();
            let snippet = std::mem::take(&mut row.snippet);
            let record = records.entry(key(&url)).or_insert_with(|| Ranked {
                row,
                score: 0.,
                rank,
                engine,
                sequence,
                host,
            });
            let weight = if name == "bing" { 0.95 } else { 1.0 };
            record.score += weight / (60.0 + rank as f64);
            record.rank = record.rank.min(rank);
            if !record.row.engines.iter().any(|s| s == name) {
                record.row.engines.push(name.to_owned());
            }
            if snippet.chars().count() > record.row.snippet.chars().count() {
                record.row.snippet = snippet;
            }
        }
    }
    let mut ranked = records.into_values().collect::<Vec<_>>();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| (a.rank, a.engine, a.sequence).cmp(&(b.rank, b.engine, b.sequence)))
    });
    let mut selected = Vec::new();
    let mut deferred = Vec::new();
    let mut hosts = HashMap::new();
    for record in ranked {
        let count = hosts.entry(record.host).or_insert(0);
        if *count >= 2 {
            deferred.push(record.row);
        } else {
            *count += 1;
            selected.push(record.row);
            if selected.len() >= limit {
                break;
            }
        }
    }
    selected.extend(
        deferred
            .into_iter()
            .take(limit.saturating_sub(selected.len())),
    );
    selected
}
