use super::*;
use std::borrow::Cow;

pub(super) fn never_started(record: &Value) -> bool {
    let recovery = &record["recovery"];
    matches!(record["state"].as_str(), Some("failed" | "terminated"))
        && record["attempt"] == 1
        && record["revision"] == 2
        && record["pid"].is_null()
        && record["pid_started_at"].is_null()
        && record["exit_code"].is_null()
        && record["output_cursor"] == 0
        && recovery["never_started"] == true
        && recovery["controllable"] == false
        && recovery["error"].is_string()
        && recovery.as_object().is_some_and(|fields| fields.len() == 3)
}

fn clip(text: &str, limit: usize) -> Cow<'_, str> {
    if text.len() <= limit || text.chars().nth(limit).is_none() {
        return Cow::Borrowed(text);
    }
    let head = text
        .char_indices()
        .nth(limit / 2)
        .map_or(0, |(offset, _)| offset);
    let tail = text
        .char_indices()
        .rev()
        .nth(limit / 4 - 1)
        .map_or(text.len(), |(offset, _)| offset);
    Cow::Owned(format!(
        "{}\n… output truncated …\n{}",
        &text[..head],
        &text[tail..]
    ))
}

impl Commands {
    pub(super) fn once_result(
        &self,
        result: &Value,
        display: &str,
        shell_name: &str,
        timeout: u64,
        check: bool,
        project_root: &Path,
    ) -> Result<Value> {
        let record = &result["process"];
        let state = record["state"].as_str().context("missing command state")?;
        let id = record["id"]
            .as_str()
            .context("missing process identifier")?;
        let cwd = record["recipe"]["cwd"]
            .as_str()
            .context("missing command cwd")?;
        let within = Path::new(cwd).starts_with(project_root);
        let stdout = clip(
            result["stdout"]
                .as_str()
                .context("missing command stdout")?,
            OUTPUT_CHARS,
        );
        let stderr = clip(
            result["stderr"]
                .as_str()
                .context("missing command stderr")?,
            OUTPUT_CHARS / 2,
        );
        let truncated = result["truncated"] == true
            || matches!(stdout, Cow::Owned(_))
            || matches!(stderr, Cow::Owned(_));
        let duration = result["duration_ms"]
            .as_f64()
            .context("missing command duration")?
            .round_ties_even()
            / 1000.;
        let cursor = result["output_cursor"]
            .as_i64()
            .context("missing command cursor")?;
        let artifacts = result["artifact_refs"]
            .as_array()
            .context("missing command artifacts")?;
        let exit = record["exit_code"].as_i64();
        let label = exit.map_or_else(|| state.to_owned(), |code| code.to_string());
        let mut lines = vec![
            format!("$ {display}"),
            format!("shell: {shell_name}"),
            format!("cwd: {cwd}"),
        ];
        if !within {
            lines.push(format!(
                "cwd_scope: outside active project ({})",
                project_root.display()
            ));
        }
        lines.extend([
            format!("process_id: {id}"),
            format!("exit: {label}"),
            format!("duration_s: {duration:?}"),
            format!("output_cursor: {cursor}"),
        ]);
        if result["timed_out"] == true {
            lines.extend([
                format!("(timed out after {timeout}s)"),
                format!("process_state: {state}"),
            ]);
            if state == "terminated" {
                lines.push("(process tree killed)".into());
            }
        }
        if truncated {
            lines.push("(output truncated)".into());
        }
        if !artifacts.is_empty() {
            let refs = artifacts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("artifact_segments: {refs}"));
        }
        for (stream, data) in [("stdout", &stdout), ("stderr", &stderr)] {
            if !data.trim().is_empty() {
                lines.extend([format!("--- {stream} ---"), data.trim_end().to_owned()]);
            }
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() && artifacts.is_empty() {
            lines.push("(no output)".into());
        }
        let descendants = live(record) && record["health"]["leader_alive"] == false;
        if descendants {
            lines.push("The command leader exited; owned descendants remain active. Use the returned process handle to inspect, wait for, or stop them.".into());
        }
        let text = lines.join("\n");
        if result["cancelled"] == true || state == "terminated" && record["pid"].is_null() {
            return Err(error("cancelled", text));
        }
        if result["timed_out"] == true {
            return Err(error("command_timeout", text));
        }
        let ok = exit.is_none_or(|status| status == 0);
        if matches!(state, "unknown_effect" | "failed") || check && !ok {
            return Err(error("tool_error", text));
        }
        Ok(json!({
            "schema":"variant1.command-result.v1", "ok":ok, "text":text,
            "stdout":stdout, "stderr":stderr, "cwd":cwd, "cwd_within_project":within,
            "process":self.envelope("process",record,None)?, "exit_code":exit,
            "duration_s":duration, "owned_descendants_running":descendants,
            "output_cursor":cursor, "artifact_refs":artifacts, "truncated":truncated,
        }))
    }
}
