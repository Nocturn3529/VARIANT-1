use super::{
    ensure_active, error, hash, hex, integer, open, response, signature, CheckedReader, Files,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::io;
use variant1_host_services::read_file::read_snapshot;

const MAX_LINES: i64 = 2_000;
const DISPLAY_LIMIT: usize = 8_000;
const PROGRAMMATIC_LIMIT: usize = 1_000_000;
const ARTIFACT_LIMIT: usize = 16_000_000;

impl Files {
    pub fn read_file(&self, args: &Value) -> Result<Value> {
        self.read_file_cancellable(args, &|| false)
    }

    pub fn read_file_cancellable(
        &self,
        args: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        ensure_active(cancelled)?;
        let path = args["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("read_file needs a 'path'")?;
        let window = !args["offset"].is_null() || !args["limit"].is_null();
        let offset =
            integer(&args["offset"], 1).context("read_file offset and limit must be integers")?;
        let limit = integer(&args["limit"], MAX_LINES)
            .context("read_file offset and limit must be integers")?;
        ensure!(
            offset >= 0,
            "read_file offset must be a 1-indexed line number"
        );
        let offset = offset.max(1) as u64;
        let limit = if limit == 0 {
            MAX_LINES
        } else {
            limit.clamp(1, MAX_LINES)
        } as u64;
        let resolved = self.resolve(path)?;
        let mut file = open(&resolved).with_context(||format!(
            "not a file at this exact path: {path}. read_file does not search subdirectories; use glob to find a filename."
        ))?;
        let before = signature(&file)?;
        ensure!(window || before.1 <= ARTIFACT_LIMIT as u64, "complete read exceeds the {ARTIFACT_LIMIT}-byte artifact limit; use explicit offset/limit windows");
        let mut reader = CheckedReader::new(&mut file, cancelled);
        let scanned = read_snapshot(
            &mut reader,
            offset,
            limit,
            DISPLAY_LIMIT,
            ARTIFACT_LIMIT,
            !window,
        );
        reader.ensure_active()?;
        if before != signature(&file)? {
            return Err(error(
                "file_changed_during_read",
                "file changed during read; retry from a fresh coherent snapshot",
            ));
        }
        let snapshot = scanned.map_err(|e|if e.kind()==io::ErrorKind::FileTooLarge {
            error("decoded_complete_read_exceeds_artifact_limit","decoded complete text exceeds the artifact limit after UTF-8 replacement; use explicit offset/limit windows")
        } else { error("file_scan_failed",e.to_string()) })?;
        let lines = snapshot.total_lines;
        if lines == 0 {
            ensure!(
                offset == 1,
                "read_file offset {offset} is past the end of the empty file"
            );
        } else {
            ensure!(
                offset <= lines,
                "read_file offset {offset} is past the end of the file ({lines} lines)"
            );
        }
        let end = offset - 1 + snapshot.selected_lines;
        let selected_hash = hash(&snapshot.selected);
        let full_hash = hex(&snapshot.decoded);
        let source = hex(&snapshot.source);
        let text = String::from_utf8(snapshot.selected)?;
        let complete = offset == 1 && end == lines && !snapshot.byte_limited;
        let filename = resolved.display();
        let display = if lines == 0 {
            format!("{filename} (empty file; 0 lines)")
        } else {
            let mut notices = Vec::new();
            if snapshot.oversized_first {
                notices.push(format!("[Line {offset} exceeded the {DISPLAY_LIMIT}-byte output ceiling; the displayed line prefix is truncated. Use grep to locate focused text in this generated/minified line.]"));
            }
            if end < lines {
                notices.push(format!(
                    "[Showing lines {offset}-{end} of {lines}. Use offset={} to continue.]",
                    end + 1
                ));
            }
            let body = format!("{filename} (lines {offset}-{end} of {lines}):\n{text}");
            if notices.is_empty() {
                body
            } else {
                format!(
                    "{}\n\n{}",
                    body.trim_end_matches(['\r', '\n']),
                    notices.join("\n")
                )
            }
        };
        let bytes = snapshot.full.as_ref().map_or(text.len(), Vec::len);
        let mut meta = json!({
            "projection":"file-content-v2", "path":resolved, "offset":offset, "end":end,
            "total_lines":lines, "selected_bytes":text.len(), "content_sha256":selected_hash,
            "full_sha256":full_hash, "source_sha256":source, "display_bytes":text.len(),
            "display_sha256":selected_hash, "display_truncated":end < lines || snapshot.byte_limited,
            "programmatic_bytes":bytes, "programmatic_sha256":if window {&selected_hash} else {&full_hash},
            "programmatic_complete":!window || !snapshot.byte_limited,
            "programmatic_scope":if window {"explicit_window"} else {"complete_file"},
            "programmatic_file_complete":!window || complete, "truncated":end < lines || snapshot.byte_limited,
            "ends_with_newline":text.ends_with(['\n','\r']),
        });
        let mut artifacts = Vec::new();
        let result = match snapshot.full {
            None => json!({
                "schema":"variant1.file-read-result.v2", "text":text, "path":resolved, "offset":offset,
                "end":end,"total_lines":lines, "complete_file":complete,
                "next_offset":if end < lines {Some(end+1)} else {None},
                "selected_sha256":selected_hash, "full_sha256":full_hash,"source_sha256":source,
            }),
            Some(raw) if raw.len() <= PROGRAMMATIC_LIMIT => Value::String(String::from_utf8(raw)?),
            Some(raw) => {
                let media = "text/plain; charset=utf-8";
                let kind = "complete_file_read";
                ensure_active(cancelled)?;
                let key = self.artifacts.put_bytes(&raw, media, kind, &self.chat_id)?;
                artifacts.push(json!({"ref":key,"sha256":full_hash,"bytes":bytes,"media_type":media,"kind":kind,"scope":self.chat_id}));
                meta["programmatic_artifact_ref"] = key.clone().into();
                meta["programmatic_artifact_retained"] = true.into();
                json!({
                    "schema":"variant1.file-read-result.v2","text":null,"path":resolved,"offset":1,
                    "end":lines,"total_lines":lines,"complete_file":true,"next_offset":null,
                    "selected_sha256":full_hash,"full_sha256":full_hash,"source_sha256":source,
                    "artifact_ref":key,"bytes":bytes,
                })
            }
        };
        Ok(response(result, &display, meta, artifacts))
    }
}
