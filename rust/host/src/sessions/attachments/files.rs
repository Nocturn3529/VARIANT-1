use super::{images, label};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BinaryHeap,
    ffi::OsStr,
    fs::{File, Metadata},
    io::{self, Read, Seek, Write},
    path::{Component, Path},
};
use variant1_runtime::artifacts::files::{Directory, Stage};

pub(super) const INLINE: u64 = 12 * 1024;
const SMALL_FILE: u64 = 200 * 1024;
const IMAGES: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "jfif", "tif", "tiff", "heic", "heif", "avif",
];
const TEXT: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "xml", "html", "htm", "css", "js", "ts", "tsx",
    "jsx", "py", "log", "yml", "yaml", "toml", "ini", "cfg", "env", "sh", "ps1", "bat", "c", "cpp",
    "h", "rs", "go", "java", "sql",
];

pub(super) enum Loaded {
    Pixels(Vec<images::Observation>),
    File {
        name: String,
        kind: &'static str,
        suffix: String,
    },
    Unavailable(String),
}

pub(super) fn validate(path: &str) -> Result<()> {
    let source = Path::new(path);
    ensure!(
        path.len() <= 32768
            && source.is_absolute()
            && !path.chars().any(char::is_control)
            && !source.components().any(|part| part == Component::ParentDir),
        "attachment path must be an absolute local path"
    );
    #[cfg(windows)]
    ensure!(
        matches!(source.components().next(),Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))),
        "attachment path must use a local drive"
    );
    Ok(())
}

fn same(before: &Metadata, after: &Metadata) -> bool {
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        before.creation_time() == after.creation_time()
            && before.file_attributes() == after.file_attributes()
            && after.file_attributes() & 0x400 == 0
    }
}

fn listing(path: &Path, before: &Metadata) -> Result<String> {
    let dir = Directory::open(path, false)?;
    let mut first = BinaryHeap::new();
    let mut count = 0;
    for item in std::fs::read_dir(&dir.path)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        count += 1;
        first.push(name);
        if first.len() > 40 {
            first.pop();
        }
    }
    let current = Directory::open(path, false)?;
    ensure!(
        same(before, &current.path.symlink_metadata()?),
        "attachment folder changed"
    );
    if count == 0 {
        return Ok("(empty)".into());
    }
    let mut lines: Vec<String> = first
        .into_sorted_vec()
        .into_iter()
        .map(|name| format!("- {}", name.replace(['\r', '\n'], " ")))
        .collect();
    if count > 40 {
        lines.push(format!("…and {} more", count - 40));
    }
    Ok(lines.join("\n"))
}

fn open(path: &Path) -> Result<File> {
    let parent = path.parent().context("missing attachment directory")?;
    Directory::open(parent, false)?.read(path.file_name().context("missing attachment name")?)
}

fn collect(file: &mut File, size: u64, limit: u64) -> Result<Vec<u8>> {
    ensure!(size <= limit, "attachment exceeds read budget");
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == size,
        "attachment changed while reading"
    );
    Ok(bytes)
}

pub(super) fn reference(name: &str, path: &str, size: u64, staged: bool) -> String {
    let source = if staged { "staged local" } else { "local" };
    format!("\n\n[Attached file: {name} - path {path}; {size} bytes; contents not inlined]\nUse read_file with focused line ranges or grep to inspect this {source} file before answering.")
}

pub(super) fn load(path: &str, image: bool, mime: &str, tiles: bool) -> Result<Loaded> {
    let source = Path::new(path);
    let name = label(source.file_name().and_then(OsStr::to_str).unwrap_or(path));
    let before = match source.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Loaded::Unavailable(format!(
                "\n\n[Attached path missing: {path}]"
            )))
        }
        meta => meta?,
    };
    if before.is_dir() {
        let entries = listing(source, &before)?;
        return Ok(Loaded::File {
            name,
            kind: "folder",
            suffix: format!("\n\n[Attached folder: {path}]\n{entries}"),
        });
    }
    ensure!(before.is_file(), "a regular file or directory is required");
    let mut file = open(source)?;
    ensure!(
        same(&before, &file.metadata()?),
        "attachment changed while opening"
    );
    let ext = source
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let size = before.len();
    let hinted = image || IMAGES.contains(&ext.as_str());
    let text = TEXT.contains(&ext.as_str());
    let mut looks_like_image = hinted;
    if hinted && size > images::MAX_PATH_BYTES {
        return Ok(Loaded::Unavailable(format!(
            "\n\n[Attached image too large: {name} ({size} bytes)]"
        )));
    }
    if !hinted && !text && size <= images::MAX_PATH_BYTES {
        let mut header = [0; 32];
        let length = file.read(&mut header)?;
        file.rewind()?;
        looks_like_image = image::guess_format(&header[..length]).is_ok();
    }
    let loaded = if looks_like_image {
        let bytes = collect(&mut file, size, images::MAX_PATH_BYTES)?;
        match images::prepare(&bytes, mime, tiles) {
            Ok(pixels) => Loaded::Pixels(pixels),
            Err(_) => {
                Loaded::Unavailable(format!("\n\n[Attached image could not be decoded: {name}]"))
            }
        }
    } else if text || size <= SMALL_FILE {
        let suffix = if size > INLINE {
            reference(&name, path, size, false)
        } else {
            let bytes = collect(&mut file, size, INLINE)?;
            let body = String::from_utf8_lossy(&bytes)
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            format!("\n\n[Attached file: {name} — path {path}]\n{body}")
        };
        Loaded::File {
            name,
            kind: "text",
            suffix,
        }
    } else {
        Loaded::File {name,kind:"path",suffix:format!("\n\n[Attached path: {path}]. Binary contents are not inlined; VARIANT-1 can open it with tools.")}
    };
    ensure!(
        same(&before, &file.metadata()?) && same(&before, &open(source)?.metadata()?),
        "attachment changed while reading"
    );
    Ok(loaded)
}

fn safe_name(name: &str) -> String {
    let mut safe = String::new();
    let mut unsupported = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            safe.push(ch);
            unsupported = false;
        } else if !unsupported {
            safe.push('-');
            unsupported = true;
        }
    }
    let safe = safe.trim_matches(['.', '-']);
    if safe.is_empty() {
        "file.txt".into()
    } else {
        safe.chars().take(120).collect()
    }
}

pub(super) fn stage(root: &Path, name: &str, body: &str) -> Result<String> {
    let digest = format!("{:x}", Sha256::digest(body.as_bytes()));
    let dir = Directory::open(root, true)?.child(&digest[..2], true)?;
    let file_name = format!("{digest}-{}", safe_name(name));
    let path = dir.path.join(&file_name);
    let mut file = match dir.read(&file_name) {
        Ok(found) => found,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            let mut pending = Stage::new(&dir)?;
            pending.writer().write_all(body.as_bytes())?;
            if let Err(e) = pending.publish(&dir, OsStr::new(&file_name), false) {
                if !e
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
                {
                    return Err(e);
                }
            }
            dir.read(&file_name)?
        }
        Err(e) => return Err(e),
    };
    let initial = file.metadata()?;
    let size = body.len() as u64;
    ensure!(
        initial.len() == size
            && collect(&mut file, size, size)? == body.as_bytes()
            && same(&initial, &file.metadata()?)
            && same(&initial, &open(&path)?.metadata()?),
        "staged attachment failed verification"
    );
    Ok(reference(
        name,
        path.to_str().context("invalid attachment path")?,
        size,
        true,
    ))
}
