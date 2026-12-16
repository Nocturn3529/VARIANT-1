use super::{Check, names};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, ErrorKind, Read},
    os::windows::{ffi::OsStringExt, fs::MetadataExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{ChildStdout, Command},
    ptr,
};
use tempfile::TempDir;
use variant1_workbench_files::windows::pin_project;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::{
    Win32::{
        Foundation::ERROR_BROKEN_PIPE,
        System::{Com::CoTaskMemFree, Pipes::PeekNamedPipe, Threading::CREATE_NO_WINDOW},
        UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_Windows, SHGetKnownFolderPath,
        },
    },
    core::GUID,
};

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut raw = ptr::null_mut();
    let result = unsafe { SHGetKnownFolderPath(id, 0, ptr::null_mut(), &mut raw) };
    if raw.is_null() {
        return None;
    }
    let path = unsafe {
        let value = (result == 0).then(|| {
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len)))
        });
        CoTaskMemFree(raw.cast());
        value?
    };
    names::folder(path.to_str()?).then_some(path)
}

pub(super) fn setup(root: &Path, objects: &Path) -> Option<(TempDir, Vec<File>)> {
    let local = known_folder(&FOLDERID_LocalAppData)?;
    let (project, mut pins) = pin_project(root).ok()?;
    pins.extend(pin_project(objects).ok()?.1);
    let (local_id, local_pins) = pin_project(&local).ok()?;
    if local_id == project
        || local.ancestors().skip(1).any(|p| match pin_project(p) {
            Ok((id, _)) => id == project,
            Err(_) => true,
        })
    {
        return None;
    }
    pins.extend(local_pins);
    let tmp = tempfile::Builder::new()
        .prefix("variant1-review-")
        .tempdir_in(local)
        .ok()?;
    Some((tmp, pins))
}

pub(super) fn command(dir: &Path) -> Option<Command> {
    let bin = known_folder(&FOLDERID_ProgramFiles)?.join(r"Git\mingw64\bin");
    let _pins = pin_project(&bin).ok()?;
    let git = bin.join("git.exe");
    let meta = fs::symlink_metadata(&git).ok()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let mut cmd = Command::new(git);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .env_clear()
        .env("SystemRoot", known_folder(&FOLDERID_Windows)?)
        .env("PATH", bin)
        .env("TEMP", dir)
        .env("TMP", dir)
        .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
        .args(["-c", "core.ignoreCase=true", "-c", "core.fileMode=false"]);
    Some(cmd)
}

pub(super) fn receive(pipe: &mut ChildStdout, buffer: &mut [u8]) -> io::Result<usize> {
    let mut available = 0;
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut available,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(0);
        }
        return Err(error);
    }
    if available == 0 {
        return Err(ErrorKind::WouldBlock.into());
    }
    let size = buffer.len().min(available as usize);
    pipe.read(&mut buffer[..size])
}

pub(super) fn absolute(value: &str, error: &'static str) -> Check<PathBuf> {
    if !names::folder(value) {
        return Err(error);
    }
    Ok(PathBuf::from(value.replace('/', r"\")))
}

#[cfg(test)]
mod tests {
    use super::super::{Side, parse, source::Source};
    use std::fs;

    #[test]
    fn listing_rejects_drive_relative_names_and_forks() {
        let rows = parse("MM docs/Notes Δ.md\0".as_bytes()).unwrap();
        assert_eq!(rows[0].side, Side::Working);
        assert_eq!(rows[1].side, Side::Staged);
        for invalid in ["?? C:file\0", "?? x:stream\0", "?? sub\\file\0", "?? con\0"] {
            assert!(parse(invalid.as_bytes()).is_err());
        }
    }

    #[test]
    fn metadata_requires_local_roots_and_rechecks_replaced_indexes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let git = path.join(".git");
        fs::write(&git, "gitdir: //example.invalid/repo/.git/worktrees/W\n").unwrap();
        assert!(Source::read(path).is_err());
        fs::remove_file(&git).unwrap();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/notes\n").unwrap();
        let first = Source::read(path).unwrap();
        assert_eq!(first.stamp.branch, "notes");
        fs::write(git.join("index"), b"v1").unwrap();
        let second = Source::read(path).unwrap();
        assert_ne!(first.stamp, second.stamp);
        fs::write(git.join("index"), b"v2").unwrap();
        assert_ne!(second.stamp, Source::read(path).unwrap().stamp);
        fs::write(git.join("index.lock"), b"").unwrap();
        assert!(Source::read(path).is_err());
    }
}
