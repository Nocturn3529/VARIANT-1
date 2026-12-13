use super::field;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) const MODEL: &str = "kokoro-v1.0.onnx";
pub(super) const VOICES: &str = "voices-v1.0.bin";
pub(super) const RUNTIME: &[&str] = &[
    "whisper-server.exe",
    "whisper.dll",
    "ggml.dll",
    "ggml-base.dll",
    "ggml-cpu.dll",
];

#[derive(Clone)]
pub(super) struct Assets {
    pub app: PathBuf,
    pub root: PathBuf,
}

pub(super) struct WhisperFiles {
    pub binary: PathBuf,
    pub model: PathBuf,
    pub drop_dir: PathBuf,
}

impl WhisperFiles {
    pub fn available(&self) -> bool {
        if !self.model.is_file() || !self.binary.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::CString::new(self.binary.as_os_str().as_bytes())
                .is_ok_and(|name| unsafe { libc::access(name.as_ptr(), libc::X_OK) == 0 })
        }
        #[cfg(windows)]
        {
            self.binary
                .parent()
                .is_some_and(|dir| RUNTIME[1..].iter().all(|name| dir.join(name).is_file()))
        }
    }
}

fn resolved(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

impl Assets {
    pub fn drop_dir(&self, provider: &str) -> PathBuf {
        self.root.join("models/speech").join(provider)
    }

    pub fn kokoro(&self) -> (PathBuf, PathBuf) {
        let drop = self.drop_dir("kokoro");
        let pair = |dir: &Path| (resolved(dir.join(MODEL)), resolved(dir.join(VOICES)));
        for dir in [&drop, &self.app.join("models/base/kokoro")] {
            let paths = pair(dir);
            if paths.0.is_file() && paths.1.is_file() {
                return paths;
            }
        }
        pair(&drop)
    }

    fn candidates(&self, name: &str) -> Vec<PathBuf> {
        if name.is_empty() {
            return Vec::new();
        }
        if let Some(relative) = name.strip_prefix("~/") {
            if let Some(home) = std::env::home_dir() {
                return vec![home.join(relative)];
            }
        }
        if Path::new(name).is_absolute() {
            return vec![PathBuf::from(name)];
        }
        vec![self.root.join(name), self.app.join(name)]
    }

    pub fn whisper(&self, config: &Value) -> WhisperFiles {
        let basename = if cfg!(windows) {
            RUNTIME[0]
        } else {
            "whisper-server"
        };
        let drop_dir = self.drop_dir("whisper");
        let configured = field(config, "binary");
        let mut binaries = Vec::new();
        let normalized = configured.replace('\\', "/");
        let relative = normalized.trim_start_matches("./");
        if matches!(
            relative.to_ascii_lowercase().as_str(),
            "bin/whisper/whisper-server"
                | "bin/whisper/whisper-server.exe"
                | "models/speech/whisper/whisper-server"
                | "models/speech/whisper/whisper-server.exe"
        ) {
            let adapted = Path::new(relative).with_file_name(basename);
            binaries.extend([self.root.join(&adapted), self.app.join(&adapted)]);
        }
        binaries.extend(self.candidates(configured));
        binaries.extend([
            drop_dir.join(basename),
            self.app.join("bin/whisper").join(basename),
        ]);
        let binary = binaries
            .iter()
            .find(|p| p.is_file())
            .unwrap_or(&binaries[0]);
        let models = self.candidates(field(config, "model"));
        let legacy = self.app.join("models/base/whisper-small.bin");
        let model = models
            .iter()
            .find(|p| p.is_file())
            .cloned()
            .or_else(|| {
                std::fs::read_dir(&drop_dir)
                    .ok()?
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|p| p.extension().is_some_and(|ext| ext == "bin") && p.is_file())
                    .map(resolved)
                    .min()
            })
            .or_else(|| legacy.is_file().then_some(legacy))
            .or_else(|| models.into_iter().next())
            .unwrap_or_else(|| drop_dir.join("whisper.bin"));
        WhisperFiles {
            binary: resolved(binary.clone()),
            model: resolved(model),
            drop_dir,
        }
    }
}
