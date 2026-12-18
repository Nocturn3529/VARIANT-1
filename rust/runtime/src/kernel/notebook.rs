use super::KernelManager;
use crate::artifacts::ArtifactStore;
use crate::output::OUTPUT_EVENT_SCHEMA;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::ser::{Serialize, SerializeSeq, Serializer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufWriter, Write};
use variant1_kernel_supervisor::bridge::{canonicalize, parse_payload};

const SCHEMA: &str = "variant1.kernel-notebook-export.v1";
const PART_LIMIT: u64 = 64 * 1024 * 1024;

struct Lines(String);

impl Serialize for Lines {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        let mut chars = self.0.char_indices().peekable();
        let mut start = 0;
        while let Some((pos, ch)) = chars.next() {
            if matches!(
                ch,
                '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'
                    ..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
            ) {
                let mut end = pos + ch.len_utf8();
                if ch == '\r' && chars.next_if(|(_, next)| *next == '\n').is_some() {
                    end += 1;
                }
                seq.serialize_element(&self.0[start..end])?;
                start = end;
            }
        }
        if start < self.0.len() {
            seq.serialize_element(&self.0[start..])?;
        }
        seq.end()
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Output {
    Stream {
        name: String,
        output_type: &'static str,
        text: Lines,
    },
    Rich(Value),
}

#[derive(serde::Serialize)]
struct Cell {
    cell_type: &'static str,
    execution_count: Option<u64>,
    id: String,
    metadata: Value,
    outputs: Vec<Output>,
    source: Lines,
}

struct Projection<'a> {
    store: &'a ArtifactStore,
    chat: &'a str,
}

fn count(item: &Value) -> Option<u64> {
    item["execution_count"].as_u64().filter(|v| *v > 0)
}

fn text(item: &Value) -> &str {
    item.as_str().unwrap_or_default()
}

impl Projection<'_> {
    fn read(&self, id: &Value, hash: &Value) -> Result<Vec<u8>> {
        let id = id.as_str().context("missing notebook artifact reference")?;
        if let Some(hash) = hash.as_str().filter(|s| !s.is_empty()) {
            ensure!(
                id.strip_prefix("artifact://sha256/") == Some(hash),
                "notebook artifact digest mismatch"
            );
        }
        self.store.read_bytes_bounded(id, self.chat, PART_LIMIT)
    }

    fn body(&self, descriptor: &Value) -> Result<Option<Value>> {
        match text(&descriptor["storage"]) {
            "inline" => Ok(Some(descriptor["data"].clone())),
            "artifact" => {
                let blob = &descriptor["artifact"];
                let bytes = self.read(&blob["ref"], &blob["sha256"])?;
                Ok(Some(match text(&descriptor["encoding"]) {
                    "binary" => STANDARD.encode(bytes).into(),
                    "json" => parse_payload(&bytes)?,
                    _ => String::from_utf8(bytes)?.into(),
                }))
            }
            _ => Ok(None),
        }
    }

    fn media(&self, event: &Value) -> Result<(Value, Value)> {
        let mut data = json!({});
        if let Some(types) = event["data"].as_object() {
            for (mime, body) in types {
                if !mime.is_empty() {
                    if let Some(value) = self.body(body)? {
                        data[mime] = value;
                    }
                }
            }
        }
        let mut meta = self
            .body(&event["metadata"])?
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if !text(&event["display_id"]).is_empty() {
            if !meta["variant1"].is_object() {
                meta["variant1"] = json!({});
            }
            meta["variant1"]["display_id"] = event["display_id"].clone();
        }
        Ok((data, meta))
    }

    fn outputs(&self, evidence: &Value) -> Result<Vec<Output>> {
        let mut outputs = Vec::new();
        let mut positions = HashMap::<&str, Vec<usize>>::new();
        let mut deferred = false;
        for event in evidence["events"].as_array().into_iter().flatten() {
            let kind = text(&event["type"]);
            if kind == "clear_output" {
                deferred = event["wait"] == true;
                if !deferred {
                    outputs.clear();
                    positions.clear();
                }
                continue;
            }
            if !matches!(
                kind,
                "stream" | "error" | "execute_result" | "display_data" | "update_display_data"
            ) {
                continue;
            }
            if deferred {
                outputs.clear();
                positions.clear();
                deferred = false;
            }
            match kind {
                "stream" => {
                    if let Some(Value::String(body)) = self.body(&event["body"])? {
                        outputs.push(Output::Stream {
                            name: event["name"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("stdout")
                                .into(),
                            output_type: "stream",
                            text: Lines(body),
                        });
                    }
                }
                "error" => {
                    let traceback = self
                        .body(&event["traceback"])?
                        .filter(Value::is_array)
                        .unwrap_or_else(|| json!([]));
                    outputs.push(Output::Rich(json!({
                        "ename":self.body(&event["ename"])?.unwrap_or_else(||json!("ExecutionError")),
                        "evalue":self.body(&event["evalue"])?.unwrap_or_else(||json!("")),
                        "output_type":"error","traceback":traceback,
                    })));
                }
                _ => {
                    let id = text(&event["display_id"]);
                    let (data, metadata) = self.media(event)?;
                    if kind == "update_display_data" {
                        for &i in positions.get(id).into_iter().flatten() {
                            if let Output::Rich(prior) = &mut outputs[i] {
                                prior["data"] = data.clone();
                                prior["metadata"] = metadata.clone();
                            }
                        }
                    } else {
                        if !id.is_empty() {
                            positions.entry(id).or_default().push(outputs.len());
                        }
                        let mut record =
                            json!({"data":data,"metadata":metadata,"output_type":kind});
                        if kind == "execute_result" {
                            record["execution_count"] = json!(count(event));
                        }
                        outputs.push(Output::Rich(record));
                    }
                }
            }
        }
        for output in &mut outputs {
            if let Output::Rich(value) = output {
                canonicalize(value)?;
            }
        }
        Ok(outputs)
    }

    fn cell(&self, row: &Value) -> Result<Cell> {
        let sequence = row["sequence"]
            .as_u64()
            .context("missing ledger sequence")?;
        let source = String::from_utf8(self.read(&row["source_ref"], &row["source_sha256"])?)?;
        let result = parse_payload(&self.read(&row["result_ref"], &row["result_sha256"])?)?;
        let info = &result["output_evidence"];
        let reference = info["ref"].as_str().filter(|s| !s.is_empty());
        let evidence = if reference.is_some() {
            parse_payload(&self.read(&info["ref"], &info["sha256"])?)?
        } else {
            Value::Null
        };
        let mut metadata = json!({"variant1":{
            "execution_id":row["execution_id"],"ledger_sequence":sequence,
            "kernel_generation":row["kernel_generation"],"status":row["status"],
            "workspace_revision":row["workspace_revision"],"workspace_fingerprint":row["workspace_fingerprint"],
            "source_ref":row["source_ref"], "result_ref":row["result_ref"],
            "output_event_schema":reference.map(|_| OUTPUT_EVENT_SCHEMA),
            "output_evidence_ref":reference,
            "output_evidence_sha256":info["sha256"].as_str().filter(|s|!s.is_empty()),
            "output_event_bounds":evidence.get("bounds").filter(|v|v.is_object()).cloned().unwrap_or_else(||json!({})),
        }});
        canonicalize(&mut metadata)?;
        Ok(Cell {
            cell_type: "code",
            execution_count: count(row),
            id: format!("cell-{sequence}"),
            metadata,
            outputs: self.outputs(&evidence)?,
            source: Lines(source),
        })
    }
}

impl KernelManager {
    pub fn export_notebook(
        &self,
        chat_id: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Value> {
        let ledger = self
            .registry()?
            .ledger
            .as_ref()
            .context("kernel storage closed")?
            .clone();
        let limit = if limit == 0 { 200 } else { limit.min(500) };
        let page = ledger.history(chat_id, after_sequence, limit, None, false)?;
        let rows = page["items"].as_array().context("missing ledger rows")?;
        let last = rows
            .last()
            .and_then(|row| row["sequence"].as_u64())
            .unwrap_or_default();
        let project = Projection {
            store: &ledger.artifacts,
            chat: chat_id,
        };
        let scratch = tempfile::tempdir_in(&self.0.config.root)?;
        let path = scratch.path().join("export.ipynb");
        let mut writer = BufWriter::new(std::fs::File::create_new(&path)?);
        writer.write_all(b"{\"cells\":[")?;
        for (index, row) in rows.iter().enumerate() {
            if index != 0 {
                writer.write_all(b",")?;
            }
            serde_json::to_writer(&mut writer, &project.cell(row)?)?;
        }
        writer.write_all(b"],\"metadata\":")?;
        let mut meta = json!({
            "kernelspec":{"display_name":"VARIANT-1 Python","language":"python","name":"python3"},
            "language_info":{"name":"python"},
            "variant1":{"schema":SCHEMA,"runtime_chat_id":chat_id,"after_sequence":after_sequence,"last_sequence":last}
        });
        canonicalize(&mut meta)?;
        serde_json::to_writer(&mut writer, &meta)?;
        writer.write_all(b",\"nbformat\":4,\"nbformat_minor\":5}")?;
        writer.flush()?;
        drop(writer);
        let id = ledger.artifacts.put_file(
            &path,
            "application/json",
            "kernel_notebook",
            chat_id,
            std::fs::metadata(&path)?.len(),
        )?;
        let blob = ledger.artifacts.stat(&id, Some(chat_id), false)?;
        Ok(
            json!({"schema":SCHEMA,"runtime_chat_id":chat_id,"artifact_ref":id,"sha256":blob.sha256,
            "bytes":blob.bytes,"cells":rows.len(),"last_sequence":last}),
        )
    }
}
