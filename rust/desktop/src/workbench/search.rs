//! Explicit local searches only. Query and results stay with the originating
//! workspace. Directory and file reads use the same guarded workbench APIs.
use super::*;
#[cfg(all(test, unix))]
mod tests;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const FILES: usize = 4096;
const DIRECTORIES: usize = 512;
const HITS: usize = 250;
const CONTENT: usize = 32 * 1024 * 1024;
const STALE: &str = "This result changed. Search the project again.";

#[derive(Clone)]
pub(crate) struct Hit {
    pub file: Selection,
    pub line: Option<u32>,
    pub snippet: String,
    root: Node,
    digest: Option<String>,
}

impl Hit {
    pub(super) fn open(self, root: &Path) -> io::Result<Done> {
        let stale = || Error::other(STALE);
        if self.file.owner.root != root {
            return Err(stale());
        }
        let path = self.file.relative();
        let dir = disk::list(root, path.parent().ok_or_else(stale)?, Some(self.root))?;
        let i = dir
            .entries
            .iter()
            .position(|e| !e.folder && e.name == self.file.name())
            .ok_or_else(stale)?;
        if Selection::in_listing(&self.file.owner, &dir, i).as_ref() != Some(&self.file) {
            return Err(stale());
        }
        let snapshot = self.file.snapshot()?;
        if self.digest.is_some_and(|expected| {
            crate::review::sha256(snapshot.text.body.as_bytes()) != expected
        }) {
            return Err(stale());
        }
        Ok(Done::Jump(
            path.to_owned(),
            snapshot,
            self.line.unwrap_or(1),
            Box::new(dir),
        ))
    }
}

#[derive(Default)]
pub(crate) struct Report {
    pub hits: Vec<Hit>,
    pub files: usize,
    pub partial: bool,
}

struct Job {
    stop: Arc<AtomicBool>,
    rx: Receiver<io::Result<Report>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

pub(crate) struct Search {
    epoch: u64,
    root: Node,
    pub query: String,
    pub text: bool,
    pub results: Option<Report>,
    pub notice: Option<&'static str>,
    pub focus: bool,
    job: Option<Job>,
}

impl Files {
    pub fn keep_search(&mut self, owner: Option<&Owner>, epoch: u64) {
        for (key, state) in &mut self.workspaces {
            if Some(key) != owner || state.search.as_ref().is_some_and(|q| q.epoch != epoch) {
                state.search = None;
            }
        }
    }
}

impl Workspace {
    pub fn search_project(&mut self, epoch: u64) {
        let Some(folder) = self.listing.as_ref() else {
            return;
        };
        self.search = Some(Search {
            epoch,
            root: folder.location.root,
            query: self.tree.filter.clone().unwrap_or_default(),
            text: false,
            focus: true,
            results: None,
            notice: None,
            job: None,
        });
    }
}

impl Search {
    pub fn pending(&self) -> bool {
        self.job.is_some()
    }

    pub fn clear(&mut self) {
        self.job = None;
        self.results = None;
        self.notice = None;
    }

    pub fn submit(&mut self, owner: &Owner) {
        self.clear();
        if self.query.trim().is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let (owner, root, query, text) = (owner.clone(), self.root, self.query.clone(), self.text);
        if std::thread::Builder::new()
            .name("search-project".into())
            .spawn(move || {
                let _ = tx.send(scan(&owner, root, &query, text, &cancel, CONTENT));
            })
            .is_err()
        {
            self.notice = Some("Couldn’t start the search.");
            return;
        }
        self.job = Some(Job { stop, rx });
    }

    pub fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(results)) => self.results = Some(results),
            _ => self.notice = Some("Project unavailable. Refresh Files and try again."),
        }
        self.job = None;
    }
}

fn ignore(name: &str, folder: bool) -> bool {
    name.starts_with('.')
        || (folder
            && matches!(
                name.to_ascii_lowercase().as_str(),
                "node_modules"
                    | "target"
                    | "vendor"
                    | "build"
                    | "dist"
                    | "__pycache__"
                    | "venv"
                    | "coverage"
            ))
}

fn excerpt(line: &str, matched: usize) -> String {
    // Limit both stored text and the amount laid out for a generated line.
    let start = line.ceil_char_boundary(matched.saturating_sub(50));
    let fragment = &line[start..];
    let end = fragment.floor_char_boundary(fragment.len().min(220));
    fragment[..end].trim().to_string()
}

fn scan(
    owner: &Owner,
    root: Node,
    query: &str,
    text: bool,
    cancel: &AtomicBool,
    mut remaining: usize,
) -> io::Result<Report> {
    let mut output = Report::default();
    let mut todo = VecDeque::from([(PathBuf::new(), root)]);
    let mut folders = 1;
    let folded = query.to_lowercase();
    while let Some((path, expected)) = todo.pop_front() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let dir = match disk::list(&owner.root, &path, Some(root)) {
            Ok(dir) if dir.location.parent == expected => dir,
            _ if path.as_os_str().is_empty() => return Err(Error::other(STALE)),
            _ => {
                output.partial = true;
                continue;
            }
        };
        output.partial |= dir.omitted;
        for (index, entry) in dir.entries.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Ok(output);
            }
            if ignore(&entry.name, entry.folder) {
                continue;
            }
            let path = dir.path.join(&entry.name);
            if path.as_os_str().len() > 4096 || path.components().count() > 24 {
                output.partial = true;
                continue;
            }
            if entry.folder {
                if folders < DIRECTORIES {
                    #[cfg(not(windows))]
                    let id = dir.location.parent.child(entry.inode);
                    #[cfg(windows)]
                    let id = entry.node;
                    todo.push_back((path, id));
                    folders += 1;
                } else {
                    output.partial = true;
                }
                continue;
            }
            if output.files >= FILES || (text && remaining == 0) || output.hits.len() >= HITS {
                output.partial = true;
                return Ok(output);
            }
            output.files += 1;
            if !text && !path.to_string_lossy().to_lowercase().contains(&folded) {
                continue;
            }
            let Some(file) = Selection::in_listing(owner, &dir, index) else {
                continue;
            };
            if !text {
                output.hits.push(Hit {
                    file,
                    line: None,
                    snippet: String::new(),
                    root,
                    digest: None,
                });
                continue;
            }
            let Ok(body) = file.read_text() else {
                output.partial = true;
                continue;
            };
            // Avoid presenting a partial last file as a complete scan.
            if body.len() > remaining {
                output.partial = true;
                return Ok(output);
            }
            remaining -= body.len();
            let mut digest = None;
            for (i, line) in body.lines().enumerate() {
                let Some(found) = line.find(query) else {
                    continue;
                };
                if output.hits.len() >= HITS {
                    output.partial = true;
                    return Ok(output);
                }
                let hash = digest.get_or_insert_with(|| crate::review::sha256(body.as_bytes()));
                output.hits.push(Hit {
                    file: file.clone(),
                    line: Some((i + 1) as u32),
                    snippet: excerpt(line, found),
                    root,
                    digest: Some(hash.clone()),
                });
            }
        }
    }
    Ok(output)
}
