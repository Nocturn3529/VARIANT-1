use regex::Regex;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;

static LABELS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([a-z][a-z0-9_]*)-([a-z0-9]{8,})\b").unwrap());
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "current", "find", "for", "get", "in", "it", "my", "of", "on", "one", "or",
    "please", "server", "that", "the", "this", "to", "tool", "tools", "use", "using", "with",
];

fn tokens(input: &str) -> HashSet<String> {
    let mut words = HashSet::new();
    for word in input
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
    {
        words.insert(word.to_owned());
        words.extend(word.split('_').filter(|s| !s.is_empty()).map(str::to_owned));
        if word.len() > 3
            && word.ends_with('s')
            && !["is", "ss", "us"]
                .iter()
                .any(|suffix| word.ends_with(suffix))
        {
            words.insert(word[..word.len() - 1].to_owned());
        }
    }
    words
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

pub(super) fn rank(index: &[Value], query: &str, width: usize) -> Value {
    let phrase = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let mut terms = tokens(&phrase);
    for word in STOPWORDS {
        terms.remove(*word);
    }
    for label in LABELS.captures_iter(&phrase) {
        if label[2].bytes().any(|c| c.is_ascii_digit()) {
            terms.remove(&label[1]);
        }
    }
    if terms.is_empty() {
        return json!([]);
    }
    let matches = |value: &str| tokens(value).intersection(&terms).count() as i64;
    let bonus = |alias: &str, qualified: &str, substring: &str| {
        100 * i64::from(phrase == alias || phrase == qualified)
            + 30 * i64::from(substring.contains(&phrase))
    };
    let mut hits = Vec::new();
    for row in index {
        let alias = text(row, "alias");
        let category = text(row, "category_id");
        let namespace = text(row, "namespace");
        let description = [
            "bundle",
            "namespace",
            "source_namespace",
            "description",
            "when",
        ]
        .map(|key| text(row, key))
        .join(" ");
        let qualified = if namespace == "tools" {
            format!("tools.{alias}")
        } else {
            alias.to_owned()
        };
        let mut score = bonus(alias, &qualified, alias)
            + 14 * matches(alias)
            + 8 * matches(category)
            + 2 * matches(&description)
            - 3 * matches(text(row, "avoid"));
        let mut methods = Vec::new();
        for method in row["methods"].as_array().into_iter().flatten() {
            let name = text(method, "alias");
            let description = matches(text(method, "description"));
            if matches(name) + description == 0 {
                continue;
            }
            let qualified = format!("{namespace}.{name}");
            let points =
                bonus(name, &qualified, &qualified) + 14 * matches(&qualified) + 2 * description;
            methods.push((Reverse(points), name, method));
            score = score.max(points);
        }
        if score <= 0 {
            continue;
        }
        let mut hit = row.clone();
        hit.as_object_mut().unwrap().remove("methods");
        if category != "base" {
            hit["select"] = format!("ipython(category='{category}')").into();
        }
        if !methods.is_empty() {
            methods.sort_by_key(|(points, name, _)| (*points, *name));
            hit["matched_methods"] = methods
                .into_iter()
                .take(3)
                .map(|(_, _, method)| {
                    let mut result = method.clone();
                    result["call"] = format!("{namespace}.{}", text(method, "signature")).into();
                    result
                })
                .collect();
        }
        hit["score"] = score.into();
        hits.push((Reverse(score), hit));
    }
    hits.sort_by_key(|(score, _)| *score);
    hits.into_iter()
        .take(width)
        .enumerate()
        .map(|(i, (_, mut hit))| {
            hit["rank"] = (i + 1).into();
            hit
        })
        .collect()
}
