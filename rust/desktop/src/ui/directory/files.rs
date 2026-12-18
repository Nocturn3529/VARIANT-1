use super::disk::{self, Node};
use crate::deck::attachments::{File, MAX_BYTES, MAX_FILES};
use std::path::Path;

pub(in crate::ui) const REFUSED: &str = "Check the selected files and open the folder again. Choose regular text files, PNGs or JPEGs up to 6 MB.";

pub(in crate::ui) struct Selected {
    path: String,
    parent: Node,
    rows: Vec<(String, Node)>,
}

impl Selected {
    pub(in crate::ui) fn read(self) -> Result<Vec<File>, &'static str> {
        let root = Path::new(&self.path);
        if !disk::valid(&self.path) || !(1..=MAX_FILES).contains(&self.rows.len()) {
            return Err(REFUSED);
        }
        self.rows
            .into_iter()
            .map(|(name, id)| {
                if !crate::deck::attachments::valid_name(&name) {
                    return Err(REFUSED);
                }
                let data = disk::read_selected(root, self.parent, &name, id, MAX_BYTES as u64)
                    .map_err(|_| REFUSED)?;
                File::from_bytes(&name, data)
            })
            .collect()
    }
}

impl super::Browser {
    pub(in crate::ui) fn files(input: &str, limit: usize) -> Self {
        Self {
            capacity: limit.clamp(1, MAX_FILES),
            ..Self::new(if disk::valid(input) { input } else { "" })
        }
    }

    pub(in crate::ui) fn selection(&self) -> Option<Selected> {
        let page = self.page.as_ref()?;
        if self.job.is_some() || self.selection.is_empty() || self.selection.len() > self.capacity {
            return None;
        }
        let rows = self
            .selection
            .iter()
            .map(|index| page.files.get(*index).cloned())
            .collect::<Option<Vec<_>>>()?;
        Some(Selected {
            path: self.input.clone(),
            parent: page.node,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::directory::Browser;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let path = path
            .to_str()
            .unwrap()
            .strip_prefix(r"\\?\")
            .unwrap_or(path.to_str().unwrap())
            .to_owned();
        let base = Path::new(&path).join("p");
        fs::create_dir(&base).unwrap();
        fs::write(base.join("a.md"), "one").unwrap();
        fs::write(base.join("β.txt"), "two").unwrap();
        (temp, base.to_str().unwrap().into())
    }

    fn open(path: &str, limit: usize) -> Browser {
        let mut browser = Browser::files(path, limit);
        browser.page = Some(disk::scan(path, None, true).unwrap());
        browser
    }

    #[test]
    fn folder_picker_never_lists_files_and_chooser_reads_only_after_selection() {
        let (_t, path) = fixture();
        let mut browser = Browser::files(&path, 3);
        assert!(browser.job.is_none() && browser.page.is_none() && browser.selection().is_none());
        assert!(disk::inspect(&path, None).unwrap().files.is_empty());
        browser = open(&path, 3);
        browser.selection = vec![1, 0];
        let batch = browser.selection().unwrap().read().unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].chip.name, "β.txt");
        assert_eq!(batch[1].chip.name, "a.md");
        browser.clear();
        assert!(browser.selection().is_none() && browser.selection.is_empty());
    }

    #[test]
    fn capacity_and_folder_replacement_prevent_loading() {
        let (_t, path) = fixture();
        let mut browser = open(&path, 1);
        browser.selection = vec![0, 1];
        assert!(browser.selection().is_none());
        browser.selection = vec![0];
        let choice = browser.selection().unwrap();
        let original = Path::new(&path);
        fs::rename(original, original.with_file_name("old")).unwrap();
        fs::create_dir(original).unwrap();
        fs::write(original.join("a.md"), "another").unwrap();
        assert!(choice.read().is_err());
    }

    #[test]
    fn swapped_or_unsupported_file_rejects_the_whole_selection() {
        let (_t, path) = fixture();
        let mut browser = open(&path, 2);
        browser.selection = vec![0, 1];
        let name = Path::new(&path).join("β.txt");
        fs::rename(&name, name.with_file_name("old")).unwrap();
        fs::write(&name, "another").unwrap();
        assert!(browser.selection().unwrap().read().is_err());
        fs::write(&name, [255, 254]).unwrap();
        let mut browser = open(&path, 3);
        browser.selection = vec![0, 1, 2];
        assert!(browser.selection().unwrap().read().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn linked_files_are_not_offered() {
        let (_t, path) = fixture();
        let root = Path::new(&path);
        std::os::unix::fs::symlink(root.join("a.md"), root.join("link")).unwrap();
        fs::hard_link(root.join("a.md"), root.join("duplicate")).unwrap();
        let listing = disk::scan(&path, None, true).unwrap();
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].0, "β.txt");
    }
}
