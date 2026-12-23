use super::{item, normal, nullable, zeroes, Git};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

type Counts = (Option<u64>, Option<u64>, bool);

fn numstat(raw: &[u8]) -> Result<HashMap<String, Counts>> {
    let mut parts = zeroes(raw)?;
    let mut counts = HashMap::new();
    while let Some(token) = parts.next() {
        let mut fields = token.splitn(3, '\t');
        let adds = item(fields.next(), "missing Git addition count")?;
        let deletes = item(fields.next(), "missing Git removal count")?;
        let mut path = fields.next().context("missing Git path")?;
        if path.is_empty() {
            item(parts.next(), "missing rename source")?;
            path = item(parts.next(), "missing rename destination")?;
        }
        let row = if adds == "-" || deletes == "-" {
            (None, None, true)
        } else {
            (Some(adds.parse()?), Some(deletes.parse()?), false)
        };
        ensure!(counts.len() < 100_000, "too many Git diff entries");
        counts.insert(normal(path), row);
    }
    Ok(counts)
}

fn parse(raw: &[u8], counts: &HashMap<String, Counts>) -> Result<Vec<Value>> {
    let mut tokens = zeroes(raw)?;
    let mut out = Vec::new();
    while let Some(token) = tokens.next() {
        let fields = token
            .strip_prefix(':')
            .context("missing Git raw record")?
            .split(' ')
            .collect::<Vec<_>>();
        ensure!(
            fields.len() == 5 && !fields[4].is_empty() && fields[4].is_ascii(),
            "invalid Git diff metadata"
        );
        let status = &fields[4][..1];
        let score = if fields[4].len() > 1 {
            Some(fields[4][1..].parse::<u8>()?)
        } else {
            None
        };
        let first = normal(item(tokens.next(), "missing Git raw path")?);
        let (original, path) = if matches!(status, "C" | "R") {
            (
                first,
                normal(item(tokens.next(), "missing rename destination")?),
            )
        } else {
            (String::new(), first)
        };
        let (adds, deletes, binary) =
            counts
                .get(&path)
                .copied()
                .unwrap_or((Some(0), Some(0), false));
        ensure!(out.len() < 100_000, "too many Git diff entries");
        out.push(json!({"path":path,"original_path":nullable(&original),"status":status,"score":score,"old_mode":fields[0],
            "new_mode":fields[1],"old_oid":fields[2],"new_oid":fields[3],"additions":adds,"deletions":deletes,"binary":binary,"content_ref":null}));
    }
    Ok(out)
}

impl Git {
    pub fn diff(
        &self,
        root: &Path,
        selector: &[String],
        paths: &[String],
        context: u64,
    ) -> Result<(Vec<Value>, Vec<u8>)> {
        let run = |options: &[&str]| {
            let mut args = vec!["diff"];
            args.extend_from_slice(options);
            args.extend([
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--find-copies",
            ]);
            args.extend(selector.iter().map(String::as_str));
            args.push("--");
            args.extend(paths.iter().map(String::as_str));
            self.checked(root, &args, false)
        };
        let counts = numstat(&run(&["--numstat", "-z"])?)?;
        let files = parse(
            &run(&["--raw", "-z", "--no-abbrev", "--full-index"])?,
            &counts,
        )?;
        let patch = run(&[
            "--binary",
            &format!("--unified={}", context.min(100)),
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ])?;
        Ok((files, patch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_rename_records() {
        assert!(parse(b":100644 100644 a b R100\0old\0", &HashMap::new()).is_err());
        assert!(numstat(b"0\t0\t\0old\0").is_err());
        assert!(numstat(b"1\t2\tfile").is_err());
        assert!(
            super::super::status::parse(b"2 R. N... 100644 100644 100644 a b R100 new\0").is_err()
        );
    }
}
