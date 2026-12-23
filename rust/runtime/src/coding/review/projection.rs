use super::*;
use regex::Regex;

const MAX_LINES: usize = 500;

fn hunks(raw: &[u8]) -> Result<Vec<(Vec<Value>, bool)>> {
    let header = Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")?;
    let mut files: Vec<(Vec<Value>, bool)> = Vec::new();
    let (mut old, mut new, mut rendered) = (0u64, 0u64, 0usize);
    let patch = String::from_utf8_lossy(raw);
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            files.push((Vec::new(), false));
            rendered = 0;
            continue;
        }
        let Some((hunks, clipped)) = files.last_mut() else {
            continue;
        };
        if let Some(m) = header.captures(line) {
            if rendered >= MAX_LINES {
                *clipped = true;
                continue;
            }
            old = m[1].parse()?;
            new = m[3].parse()?;
            let old_lines = m.get(2).map_or("1", |c| c.as_str()).parse::<u64>()?;
            let new_lines = m.get(4).map_or("1", |c| c.as_str()).parse::<u64>()?;
            hunks.push(json!({"oldStart":old,"oldLines":old_lines,"newStart":new,"newLines":new_lines,"lines":[]}));
            continue;
        }
        let Some(current) = hunks.last_mut() else {
            continue;
        };
        if rendered >= MAX_LINES {
            *clipped = true;
            continue;
        }
        let entry = match line.as_bytes().first() {
            Some(b'+') => {
                let value = json!({"kind":"add","text":&line[1..],"newNo":new});
                new += 1;
                value
            }
            Some(b'-') => {
                let value = json!({"kind":"del","text":&line[1..],"oldNo":old});
                old += 1;
                value
            }
            Some(b' ') => {
                let value = json!({"kind":"ctx","text":&line[1..],"oldNo":old,"newNo":new});
                old += 1;
                new += 1;
                value
            }
            _ => continue,
        };
        current["lines"].as_array_mut().unwrap().push(entry);
        rendered += 1;
    }
    Ok(files)
}

impl CodingRuntime {
    pub fn review_files(&self, id: &str, requested: &Value) -> Result<Vec<Value>> {
        self.review(id, requested)?;
        self.rows(
            "SELECT * FROM coding_review_file WHERE review_id=? ORDER BY position",
            [id],
        )
    }

    pub fn project_files(&self, id: &str, requested: &Value) -> Result<Vec<Value>> {
        let review = self.review(id, requested)?;
        let files = self.review_files(id, requested)?;
        let access = grant(required(&review, "repository_id")?, &review["scope"]);
        let root = Path::new(required(&review, "root")?);
        let read = |reference: &str| {
            self.0
                .artifacts
                .read_bytes_bounded(reference, &access, git::MAX_BYTES as u64)
        };
        let mut patch = if let Some(reference) = review["patch_ref"].as_str() {
            let bytes = read(reference)?;
            ensure!(
                sha(&bytes) == review["patch_sha256"],
                "review patch digest changed"
            );
            hunks(&bytes)?
        } else {
            Vec::new()
        }
        .into_iter();
        let mut result = Vec::new();
        for mut file in files {
            let status = required(&file, "status")?;
            let name = required(&file, "path")?;
            let relative = Path::new(name);
            ensure!(
                relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "invalid review file path"
            );
            let (hunks, truncated) = if status == "?" && file["patch_ref"] != review["patch_ref"] {
                let data = read(required(&file, "patch_ref")?)?;
                let content = String::from_utf8_lossy(&data);
                let count = content.lines().count();
                let lines = content
                    .lines()
                    .take(MAX_LINES)
                    .enumerate()
                    .map(|(i, line)| json!({"kind":"add","text":line,"newNo":i+1}))
                    .collect::<Vec<_>>();
                let rows = if lines.is_empty() {
                    Vec::new()
                } else {
                    vec![
                        json!({"oldStart":1,"oldLines":0,"newStart":1,"newLines":count,"lines":lines}),
                    ]
                };
                (rows, count > MAX_LINES)
            } else {
                patch.next().unwrap_or_default()
            };
            let evidence = json!({"absPath":root.join(relative),"label":relative.file_name().and_then(|s|s.to_str()).unwrap_or(name),
                "action":match status{"A"|"?"=>"create","D"=>"delete",_=>"update"},"added":file["additions"].as_u64().unwrap_or_default(),
                "removed":file["deletions"].as_u64().unwrap_or_default(),"truncated":truncated||file["binary"]==true,"hunks":hunks});
            file.as_object_mut()
                .unwrap()
                .extend(evidence.as_object().unwrap().clone());
            result.push(file);
        }
        Ok(result)
    }
}
