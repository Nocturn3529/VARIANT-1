use super::*;
use serde_json::json;

#[test]
fn detects_missing_characters_in_source_order_and_ignores_document_metadata() -> Result<()> {
    let title = "ZZA BCDEFGHIJKLMNOPQRSTU";
    let payload = Book::new(title, &|| false).finish()?;
    let mut metrics = json!({});
    let findings =
        validation::validate(&payload, &json!({"title":title}), &mut metrics, &|| false)?;
    assert_eq!(metrics["expected_text_characters"], 23);
    assert_eq!(metrics["missing_text_characters"], 23);
    assert_eq!(metrics["blank_pages"], 1);
    assert_eq!(findings.len(), 22);
    assert_eq!(findings[0]["code"], "pdf_blank_page");
    assert_eq!(
        findings[1],
        json!({
            "severity":"error","code":"pdf_text_loss","location":{"codepoint":"U+005A"},
            "message":"PDF lost 2 occurrence(s) of U+005A from its saved specification."
        })
    );
    assert_eq!(findings[2]["location"]["codepoint"], "U+0041");
    assert_eq!(findings[21]["code"], "pdf_text_loss_more");
    assert_eq!(
        findings[21]["message"],
        "PDF lost text from 2 additional codepoints."
    );
    Ok(())
}

#[test]
fn extracts_literal_and_hex_runs_and_counts_repetitions_on_each_page() -> Result<()> {
    let run = (0x4e00..0x4ec0)
        .filter_map(char::from_u32)
        .collect::<String>();
    let spec = json!({"blocks":[
        {"type":"paragraph","text":run},
        {"type":"page_break"},
        {"type":"paragraph","text":"   \t  "},
        {"type":"page_break"},
        {"type":"bullets","items":["q","q"," Ω ",0,null,false]},
        {"type":"table","rows":[["b",true]]}
    ]});
    let mut metrics = json!({});
    let (payload, findings) = build(&spec, &|| false, &mut metrics)?;
    assert_eq!(metrics["pages"], 3);
    assert_eq!(metrics["blank_pages"], 1);
    assert_eq!(metrics["expected_text_characters"], 200);
    assert_eq!(metrics["missing_text_characters"], 0);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["location"]["page"], 2);
    let mut changed = spec;
    changed["blocks"][4]["items"][0] = "qq".into();
    let findings = validation::validate(&payload, &changed, &mut metrics, &|| false)?;
    assert_eq!(metrics["expected_text_characters"], 201);
    assert_eq!(metrics["missing_text_characters"], 1);
    assert_eq!(findings[1]["location"]["codepoint"], "U+0071");
    Ok(())
}

#[test]
fn missing_maps_or_invalid_streams_do_not_count_as_verified() -> Result<()> {
    let spec = json!({"title":"Lossless"});
    let mut metrics = json!({});
    let (payload, _) = build(&spec, &|| false, &mut metrics)?;
    for key in [
        b"/ToUnicode".as_slice(),
        b"/Contents",
        b"/FlateDecode",
        b"startxref",
    ] {
        let mut altered = payload.clone();
        let at = altered.windows(key.len()).position(|s| s == key).unwrap();
        altered[at] = b'!';
        assert!(validation::validate(&altered, &spec, &mut metrics, &|| false).is_err());
    }
    assert!(validation::validate(&payload, &spec, &mut metrics, &|| true).is_err());
    Ok(())
}

#[test]
fn refuses_oversized_lists_instead_of_omitting_tail_content() {
    for block in [
        json!({"type":"bullets","items":vec!["item";10_001]}),
        json!({"type":"table","rows":vec![["cell"];50_001]}),
    ] {
        let spec = json!({"blocks":[block]});
        let err = build(&spec, &|| false, &mut json!({})).unwrap_err();
        assert!(err.to_string().contains("exceeds limit"));
    }
}
