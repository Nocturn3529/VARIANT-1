use super::{blocks, extract, list, text};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;

fn expected(
    spec: &Value,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<char>, HashMap<char, usize>)> {
    let mut order = Vec::new();
    let mut counts = HashMap::new();
    let mut count = |item: &Value| -> Result<()> {
        ensure!(!cancelled(), "PDF publication cancelled");
        if item.is_null()
            || item == false
            || item.as_f64() == Some(0.0)
            || item.as_array().is_some_and(Vec::is_empty)
            || item.as_object().is_some_and(serde_json::Map::is_empty)
        {
            return Ok(());
        }
        for ch in text(item)?
            .chars()
            .filter(|ch| !ch.is_whitespace() && !matches!(*ch, '\u{1c}'..='\u{1f}'))
        {
            *counts.entry(ch).or_insert_with(|| {
                order.push(ch);
                0
            }) += 1;
        }
        Ok(())
    };
    count(&spec["title"])?;
    for block in blocks(spec)? {
        match block["type"].as_str().unwrap_or_default() {
            "bullets" => list(&block["items"])?.iter().try_for_each(&mut count)?,
            "table" => {
                for row in list(&block["rows"])? {
                    row.as_array()
                        .context("PDF table rows must be arrays")?
                        .iter()
                        .try_for_each(&mut count)?;
                }
            }
            "page_break" => {}
            "image" => count(&block["alt"])?,
            _ => count(&block["text"])?,
        }
    }
    Ok((order, counts))
}

pub(super) fn validate(
    payload: &[u8],
    spec: &Value,
    metrics: &mut Value,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Value>> {
    let (mut order, mut counts) = expected(spec, cancelled)?;
    metrics["expected_text_characters"] = counts.values().sum::<usize>().into();
    let mut findings = Vec::new();
    let pages = extract::pages(payload, cancelled, &mut counts)?;
    metrics["pages"] = pages.len().into();
    for (index, visible) in pages.into_iter().enumerate() {
        if !visible {
            findings.push(json!({"severity":"warning","code":"pdf_blank_page",
                "message":"PDF page has no extractable text.","location":{"page":index+1}}));
        }
    }
    metrics["blank_pages"] = findings.len().into();
    metrics["missing_text_characters"] = counts.values().sum::<usize>().into();
    order.retain(|ch| counts[ch] > 0);
    for ch in order.iter().take(20) {
        let code = format!("U+{:04X}", *ch as u32);
        let occurrences = counts[ch];
        findings.push(json!({"severity":"error","code":"pdf_text_loss",
            "message":format!("PDF lost {occurrences} occurrence(s) of {code} from its saved specification."),
            "location":{"codepoint":code}}));
    }
    if order.len() > 20 {
        findings.push(json!({"severity":"error","code":"pdf_text_loss_more",
            "message":format!("PDF lost text from {} additional codepoints.", order.len()-20),
            "location":{}}));
    }
    Ok(findings)
}

pub(in crate::artifact_tools::publication) fn check_report(
    report: &Value,
    source: &str,
    output: &str,
) -> Result<()> {
    let metrics = &report["metrics"];
    let expected = metrics["expected_text_characters"].as_u64();
    let missing = metrics["missing_text_characters"].as_u64();
    let loss = report["findings"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|f| f["severity"] == "error" && f["code"] == "pdf_text_loss")
    });
    ensure!(
        report["source_ref"] == source
            && report["output_ref"] == output
            && matches!((expected, missing), (Some(total), Some(lost)) if lost <= total && (lost != 0) == loss),
        "PDF text verification missing or stale. Render the PDF again."
    );
    Ok(())
}
