use super::*;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Folder {
    Profile,
    Configuration,
    Logs,
    Whisper,
    Kokoro,
    Models,
    Plugins,
}

impl Folder {
    fn components(self) -> &'static [&'static str] {
        match self {
            Self::Profile => &[],
            Self::Configuration => &["config"],
            Self::Logs => &["logs"],
            Self::Whisper => &["models", "speech", "whisper"],
            Self::Kokoro => &["models", "speech", "kokoro"],
            Self::Models => &["models", "user"],
            Self::Plugins => &["config", "plugins"],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::Configuration => "Configuration",
            Self::Logs => "Logs",
            Self::Whisper => "Whisper",
            Self::Kokoro => "Kokoro",
            Self::Models => "Models",
            Self::Plugins => "Plugins",
        }
    }

    fn verified(self, profile: &Path) -> Option<PathBuf> {
        if !profile.is_absolute() || !profile.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let mut path = profile.canonicalize().ok()?;
        for segment in self.components() {
            path.push(segment);
            if !path.symlink_metadata().ok()?.is_dir() {
                return None;
            }
        }
        (path.canonicalize().ok()? == path && path.to_str().is_some()).then_some(path)
    }

    fn reveal(self, profile: &Path, expected: &Path) -> bool {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::NSString;
        let Some(path) = self.verified(profile).filter(|p| p == expected) else {
            return false;
        };
        path.to_str().is_some_and(|target| {
            NSWorkspace::sharedWorkspace().selectFile_inFileViewerRootedAtPath(
                Some(&NSString::from_str(target)),
                &NSString::from_str(""),
            )
        })
    }
}

#[derive(Default)]
pub(super) struct Folders {
    items: Vec<(Folder, Option<PathBuf>)>,
    checked: Option<Instant>,
    failed: bool,
}

impl Folders {
    pub(super) fn show(&mut self, ui: &mut Ui, profile: &Path, allowed: bool, which: &[Folder]) {
        if !allowed {
            self.checked = None;
            ui.weak(
                "Reveal in Finder is available in the connected main window of a regular profile.",
            );
            return;
        }
        if self
            .checked
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            self.items = [
                Folder::Profile,
                Folder::Configuration,
                Folder::Logs,
                Folder::Whisper,
                Folder::Kokoro,
                Folder::Models,
                Folder::Plugins,
            ]
            .into_iter()
            .map(|id| (id, id.verified(profile)))
            .collect();
            self.checked = Some(Instant::now());
        }
        ui.weak("Reveal in Finder");
        ui.horizontal_wrapped(|ui| {
            for (folder, path) in &self.items {
                if !which.contains(folder) {continue;}
                let hit = ui.add_enabled(path.is_some(), Button::new(folder.name()))
                    .on_disabled_hover_text("Missing or unverified folder. Reveal does not create directories or follow symbolic links.");
                if hit.clicked() && let Some(path) = path {
                    self.failed = !folder.reveal(profile,path);
                    self.checked = None;
                }
            }
        });
        if self.failed {
            ui.weak("Couldn’t reveal this folder. Check that it still exists in this profile.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logs_and_voice_directories_must_exist_without_redirection() {
        for folder in [Folder::Logs, Folder::Whisper, Folder::Kokoro] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            assert_eq!(folder.verified(root), None);
            let target = root.join(folder.components().join("/"));
            std::fs::create_dir_all(&target).unwrap();
            assert_eq!(folder.verified(root), target.canonicalize().ok());
            std::fs::remove_dir(&target).unwrap();
            std::os::unix::fs::symlink(root, target).unwrap();
            assert_eq!(folder.verified(root), None);
        }
    }
    #[test]
    fn configuration_requires_a_real_profile_subdirectory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = root.join("config");
        assert_eq!(Folder::Configuration.verified(root), None);
        std::fs::create_dir(&config).unwrap();
        assert_eq!(
            Folder::Configuration.verified(root),
            config.canonicalize().ok()
        );
        std::fs::remove_dir(&config).unwrap();
        std::os::unix::fs::symlink(root, &config).unwrap();
        assert_eq!(Folder::Configuration.verified(root), None);
    }
    #[test]
    fn reveal_requires_an_existing_profile_directory_at_every_step() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for folder in [Folder::Models, Folder::Plugins] {
            let [parent, child] = folder.components() else {
                unreachable!()
            };
            assert_eq!(folder.verified(root), None);
            let base = root.join(parent);
            let target = base.join(child);
            std::fs::create_dir(&base).unwrap();
            std::fs::write(&target, b"").unwrap();
            assert_eq!(folder.verified(root), None);
            std::fs::remove_file(&target).unwrap();
            std::os::unix::fs::symlink(root, &target).unwrap();
            assert_eq!(folder.verified(root), None);
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            assert_eq!(folder.verified(root), target.canonicalize().ok());
            let moved = root.join(format!("{parent}-backup"));
            std::fs::rename(&base, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &base).unwrap();
            assert_eq!(folder.verified(root), None);
        }
    }
}
