//! Choose an existing folder only. The user still reviews the full filename,
//! and the host is the only writer, using the same no-replace operation.
use super::*;
#[cfg(any(windows, target_os = "linux"))]
use crate::ui::directory::{Browser, Decision};
#[cfg(target_os = "macos")]
use crate::ui::folder::{Purpose, open};
use std::path::Path;

#[cfg(target_os = "macos")]
pub(super) struct Picker(std::sync::mpsc::Receiver<Option<String>>);
#[cfg(any(windows, target_os = "linux"))]
pub(super) struct Picker(Box<Browser>);

impl Picker {
    #[cfg(target_os = "macos")]
    pub(super) fn new(ui: &Ui) -> Self {
        // The profile picker refuses creation and alias resolution.
        Self(open(ui.ctx().clone(), Purpose::Profile))
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn new(_: &Ui) -> Self {
        let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        Self(Box::new(Browser::new(
            &std::env::var(key).unwrap_or_default(),
        )))
    }

    #[cfg(target_os = "macos")]
    fn poll(&mut self, ui: &mut Ui) -> Option<Option<String>> {
        use std::sync::mpsc::TryRecvError;
        match self.0.try_recv() {
            Err(TryRecvError::Empty) => {
                ui.weak("Choosing destination folder…");
                None
            }
            Ok(path) => Some(path),
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn poll(&mut self, ui: &mut Ui) -> Option<Option<String>> {
        match self.0.show(ui.ctx(), "Choose destination folder", false) {
            Decision::Pending => None,
            Decision::Cancel => Some(None),
            Decision::Selected(path) => Some(Some(path)),
        }
    }
}

impl Choice {
    pub(super) fn pick_folder(&mut self, ui: &mut Ui) -> bool {
        let Some(picker) = self.picker.as_mut() else {
            return false;
        };
        if let Some(path) = picker.poll(ui) {
            self.picker = None;
            if let Some(folder) = path {
                self.set_folder(&folder);
            }
            ui.ctx().request_repaint();
        }
        true
    }

    fn set_folder(&mut self, folder: &str) {
        let name = Path::new(self.path.as_str())
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| self.path.ends_with(s))
            .unwrap_or(match self.format {
                Format::Markdown => "view.md",
                Format::JsonLines => "view.jsonl",
            });
        let proposed = Path::new(folder).join(name);
        if let Some(path) = proposed.to_str().filter(|p| destination::valid(p)) {
            self.path = Zeroizing::new(path.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_only_proposes_a_path_for_separate_review() {
        let root = if cfg!(windows) { r"C:\Notes" } else { "/notes" };
        let mut choice = Choice {
            format: Format::JsonLines,
            ..Choice::default()
        };
        choice.set_folder(root);
        assert_eq!(
            Path::new(choice.path.as_str()),
            Path::new(root).join("view.jsonl")
        );
        choice.path = Zeroizing::new("résumé.jsonl".into());
        choice.set_folder(root);
        assert_eq!(
            Path::new(choice.path.as_str()),
            Path::new(root).join("résumé.jsonl")
        );
        let before = choice.path.clone();
        choice.set_folder("relative");
        assert_eq!(choice.path, before);
    }
}
