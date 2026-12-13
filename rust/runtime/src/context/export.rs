use super::*;
use crate::artifacts::files::{regular_or_missing, Stage};
use std::{fs::File, io::Write};

struct Writer<'a> {
    file: &'a mut File,
    sha: Sha256,
    bytes: u64,
    markdown: bool,
    cancel: &'a Cancellation,
}

impl Writer<'_> {
    fn write(&mut self, s: &str) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "context export cancelled");
        self.file.write_all(s.as_bytes())?;
        self.sha.update(s.as_bytes());
        self.bytes += s.len() as u64;
        Ok(())
    }

    fn line(&mut self, row: &Value) -> Result<()> {
        self.write(&serde_json::to_string(row)?)?;
        self.write("\n")
    }

    fn content(&mut self, key: &str, part: &str, raw: &str) -> Result<()> {
        if self.markdown {
            for line in raw.split_inclusive('\n') {
                self.write("    ")?;
                self.write(line)?;
            }
            self.write("\n\n")?;
        } else {
            let mut start = 0;
            let mut offset = 0;
            loop {
                let end = raw[start..]
                    .char_indices()
                    .nth(16384)
                    .map(|(at, _)| start + at)
                    .unwrap_or(raw.len());
                let piece = &raw[start..end];
                let mut row = json!({"type":"content","source_id":key,"part":part,"text":piece,"offset":offset,
                    "offset_unit":"Unicode characters","integrity":"verified","eof":end==raw.len()});
                offset += piece.chars().count();
                if end == raw.len() {
                    row["total_chars"] = offset.into()
                }
                self.line(&row)?;
                if end == raw.len() {
                    break;
                }
                start = end;
            }
        }
        Ok(())
    }
}

impl Access<'_> {
    pub(super) fn export(&self, view: &View, args: &Value) -> Result<Value> {
        ensure!(
            self.caller["surface"] == "websocket",
            "context export requires an operator"
        );
        let format = if args.get("format").is_none() {
            "jsonl"
        } else {
            text(args, "format", 16)?
        };
        ensure!(
            matches!(format, "jsonl" | "markdown"),
            "invalid export format"
        );
        let overwrite = match args.get("overwrite") {
            None => false,
            Some(v) => v.as_bool().context("invalid overwrite choice")?,
        };
        let file = Path::new(text(args, "path", 32768)?);
        ensure!(file.is_absolute(), "choose an absolute destination");
        let name = file.file_name().context("missing export filename")?;
        let folder = Directory::open(file.parent().context("missing export directory")?, false)?;
        let target = folder.path.join(name);
        ensure!(
            !target.starts_with(Directory::open(&self.service.root, false)?.path),
            "cannot overwrite runtime storage"
        );
        ensure!(
            !regular_or_missing(&target)? || overwrite,
            "destination already exists"
        );
        let descriptor = json!({"schema":"variant1.context-export.v1","view_id":view.id,"chat_id":view.chat,
            "status":self.status(view)?,"format":format,
            "coverage":"Retained text and visible snapshot projections. Referenced binary artifacts are omitted."});
        let mut stage = Stage::new(&folder)?;
        let mut out = Writer {
            file: stage.writer(),
            sha: Sha256::new(),
            bytes: 0,
            markdown: format == "markdown",
            cancel: self.cancel,
        };
        if out.markdown {
            out.write(&format!(
                "# External session context\n\n    {descriptor}\n\n"
            ))?;
        } else {
            let mut row = descriptor;
            row["type"] = "view".into();
            out.line(&row)?;
        }
        let mut sources = 0usize;
        let mut parts = 0usize;
        let mut omitted = 0usize;
        let mut omissions = Vec::new();
        let mut after = 0usize;
        loop {
            let page = self.page(view, &json!({"after":after,"limit":PAGE}), false)?;
            for source in page["items"].as_array().context("invalid export page")? {
                sources += 1;
                let key = text(source, "source_id", 1024)?;
                if out.markdown {
                    out.write(&format!("## Source {sources}\n\n    {source}\n\n"))?;
                } else {
                    out.line(&json!({"type":"source","source":source}))?;
                }
                let kinds: &[&str] = if source["kind"] == "cell" {
                    &["source", "result", "output"]
                } else {
                    &["result"]
                };
                for part in kinds {
                    self.check()?;
                    if out.markdown {
                        out.write(&format!("### {part}\n\n"))?
                    }
                    match self.expand_text(view, source, part) {
                        Ok(raw) => {
                            out.content(key, part, &raw)?;
                            parts += 1
                        }
                        Err(error) if error.is::<Unavailable>() => {
                            omitted += 1;
                            let mut entry = json!({"source_id":key,"part":part,"reason":"retained source part unavailable"});
                            if omissions.len() < 100 {
                                omissions.push(entry.clone())
                            }
                            if out.markdown {
                                out.write("Recorded omission of an unavailable source part.\n\n")?
                            } else {
                                entry["type"] = "omission".into();
                                out.line(&entry)?
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            if page["has_more"] != true {
                break;
            }
            after = number(&page, "next_cursor", 0)?;
            ensure!(after > 0, "invalid export cursor");
            self.request("authorize", view, 0, "")?;
        }
        let mut summary =
            json!({"source_count":sources,"part_count":parts,"omission_count":omitted});
        if out.markdown {
            out.write(&format!("Export summary\n\n    {summary}\n"))?
        } else {
            summary["type"] = "complete".into();
            out.line(&summary)?
        }
        let bytes = out.bytes;
        let sha = format!("{:x}", out.sha.finalize());
        stage.writer().sync_all()?;
        let current = self.view(&view.id)?;
        ensure!(
            current.source == view.source
                && current.child == view.child
                && current.watermarks == view.watermarks,
            "context changed during export"
        );
        self.check()?;
        stage.publish(&folder, name, overwrite)?;
        Ok(
            json!({"path":target,"format":format,"view_id":view.id,"bytes":bytes,"sha256":sha,"source_count":sources,"part_count":parts,
            "omission_count":omitted,"omissions":omissions,"omissions_truncated":omitted>omissions.len()}),
        )
    }
}
