use std::{
    fs::{self, File, OpenOptions},
    io::{Error, ErrorKind, Result},
    mem::{offset_of, size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use variant1_workbench_files::{
    is_windows_project_path,
    windows::{Node, pin_project},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub(super) const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PATH_UNITS: usize = 259;
const PREFIX: &str = ".v1-dl-";
const RANDOM: usize = 12;

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.trim() == name
        && name.encode_utf16().count() <= 240
        && !name.contains(['/', '\\'])
        && !name.chars().any(|c| {
            matches!(c,
            '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        && is_windows_project_path(&format!(r"C:\{name}"))
}

fn changed() -> Error {
    Error::other("The download or its destination changed.")
}

fn identity(file: &File) -> Result<(u64, [u8; 16])> {
    let mut info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(Error::last_os_error());
    }
    if info.FileId.Identifier == [0; 16] {
        return Err(changed());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn directory(path: &Path, owned: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    if owned {
        options
            .access_mode(FILE_READ_ATTRIBUTES | DELETE | FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    } else {
        options.access_mode(FILE_READ_ATTRIBUTES);
    }
    let file = options
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(changed());
    }
    Ok(file)
}

fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(ErrorKind::AlreadyExists.into()),
    }
}

pub(super) struct Output {
    destination: PathBuf,
    path: PathBuf,
    parent: Node,
    _pins: Vec<File>,
    stage: File,
    published: bool,
}

impl Output {
    pub(super) fn new(dest: &Path, profile: &Path) -> Result<Self> {
        let executable = std::env::current_exe()?;
        let base = dest.parent().ok_or_else(changed)?;
        let name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| valid_name(n))
            .ok_or_else(changed)?;
        if base.join(name).as_os_str() != dest.as_os_str()
            || dest.as_os_str().encode_wide().count() > MAX_PATH_UNITS
            || base.iter().any(|part| {
                let part = part.to_string_lossy().to_ascii_lowercase();
                part.starts_with(PREFIX)
                    || part.starts_with(".variant1-stage-")
                    || part.starts_with(".variant1-save-")
            })
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let (parent, pins) = pin_project(base)?;
        let profile = identity(&directory(profile, false)?)?;
        let app = identity(&directory(executable.parent().ok_or_else(changed)?, false)?)?;
        for ancestor in &pins {
            if [profile, app].contains(&identity(ancestor)?) {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }
        absent(dest)?;
        // Leave space for WebView2's intermediate suffix in the same folder.
        let plain = base.as_os_str().encode_wide().count() + PREFIX.len() + RANDOM + 3;
        if plain + ".crdownload".len() > MAX_PATH_UNITS {
            return Err(ErrorKind::InvalidInput.into());
        }
        let folder = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(RANDOM)
            .tempdir_in(base)?
            .keep();
        let stage = directory(&folder, true)?;
        let mut path = folder.join("d");
        if let Some(ext) = dest.extension()
            && plain + 1 + ext.encode_wide().count() + ".crdownload".len() <= MAX_PATH_UNITS
        {
            path.set_extension(ext);
        }
        absent(&path)?;
        Ok(Self {
            destination: dest.into(),
            path,
            parent,
            _pins: pins,
            stage,
            published: false,
        })
    }

    fn check(&self) -> Result<()> {
        let folder = self.path.parent().ok_or_else(changed)?;
        if pin_project(folder.parent().ok_or_else(changed)?)?.0 != self.parent
            || identity(&directory(folder, false)?)? != identity(&self.stage)?
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn publish(mut self, expected: u64) -> Result<()> {
        self.check()?;
        let file = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL)
            .open(&self.path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(Error::last_os_error());
        }
        let length = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
            || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                != 0
            || info.nNumberOfLinks != 1
            || length > MAX_BYTES
            || length != expected
        {
            return Err(changed());
        }
        rename(&file, &self.destination)?;
        self.published = true;
        Ok(())
    }
}

// Rename the checked handle in place so alternate streams survive. The zeroed
// FILE_RENAME_INFO header leaves ReplaceIfExists false even for a late collision.
fn rename(file: &File, dest: &Path) -> Result<()> {
    const CAPACITY: usize = size_of::<FILE_RENAME_INFO>() + 2 * MAX_PATH_UNITS;
    let mut buffer = [0u64; CAPACITY.div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let name: Vec<_> = dest.as_os_str().encode_wide().collect();
    if name.len() > MAX_PATH_UNITS {
        return Err(ErrorKind::InvalidInput.into());
    }
    // The variable-length FileName starts inside the aligned header.
    let ok = unsafe {
        (*info).FileNameLength = (name.len() * 2) as u32;
        let start = info
            .byte_add(offset_of!(FILE_RENAME_INFO, FileName))
            .cast::<u16>();
        start.copy_from_nonoverlapping(name.as_ptr(), name.len());
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            CAPACITY as u32,
        )
    };
    if ok == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.published && self.check().is_ok() {
            let _ = fs::remove_file(&self.path);
        }
        // Delete only the original, now empty directory. Never traverse siblings.
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                self.stage.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::{symlink_dir, symlink_file};
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    fn example() -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join("VARIANT-1");
        let folder = root.path().join("Save here Ω");
        fs::create_dir(&profile)?;
        fs::create_dir(&folder)?;
        Ok((root, profile, folder.join("Résumé 文档.bin")))
    }

    #[test]
    fn accepts_plain_unicode_names_but_no_devices_streams_or_display_tricks() {
        assert!(valid_name("A useful résumé 例.pdf"));
        for name in [
            "",
            ".",
            "..",
            ".hidden",
            " a",
            "a.",
            "a ",
            "a:b",
            "a/b",
            "a\\b",
            "x*",
            "a\nb",
            "NUL",
            "cOn .txt",
            "COM¹.txt",
            "Lpt2",
            "a\u{202e}txt",
            "a\u{2060}.pdf",
        ] {
            assert!(!valid_name(name), "{name:?}");
        }
        assert!(!valid_name(&"x".repeat(241)));
    }

    #[test]
    fn fresh_download_preserves_the_zone_stream_and_retires_staging() -> Result<()> {
        let (_root, profile, dest) = example()?;
        let out = Output::new(&dest, &profile)?;
        let path = out.path().to_owned();
        let stage = path.parent().unwrap();
        assert!(path.is_absolute() && !path.exists() && !dest.exists());
        assert_eq!(stage.parent(), dest.parent());
        assert_eq!(path.extension(), dest.extension());
        fs::write(&path, b"download")?;
        let zone = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        let stream = |p: &Path| {
            let mut value = p.as_os_str().to_owned();
            value.push(":Zone.Identifier");
            value
        };
        fs::write(stream(&path), zone)?;
        out.publish(8)?;
        assert_eq!(fs::read(&dest)?, b"download");
        assert_eq!(fs::read(stream(&dest))?, zone);
        assert!(!stage.exists());
        Ok(())
    }

    #[test]
    fn simultaneous_saves_do_not_overwrite_a_winner_or_an_existing_destination() -> Result<()> {
        let (_root, profile, dest) = example()?;
        let first = Output::new(&dest, &profile)?;
        let second = Output::new(&dest, &profile)?;
        assert_ne!(first.path(), second.path());
        fs::write(first.path(), b"first")?;
        fs::write(second.path(), b"other")?;
        first.publish(5)?;
        assert!(second.publish(5).is_err());
        assert!(Output::new(&dest, &profile).is_err());
        assert_eq!(fs::read(&dest)?, b"first");
        assert_eq!(fs::read_dir(dest.parent().unwrap())?.count(), 1);
        Ok(())
    }

    #[test]
    fn refuses_profile_application_staging_and_nonlocal_or_ambiguous_targets() -> Result<()> {
        let (root, profile, dest) = example()?;
        fs::create_dir(profile.join("nested"))?;
        let out = Output::new(&dest, &profile)?;
        for path in [
            profile.join("nested/data"),
            root.path().join("variant-1/file"),
            std::env::current_exe()?.with_file_name("unexpected.bin"),
            out.path().with_file_name("other.txt"),
            root.path().join("..").join("test"),
            root.path().join("NUL.dat"),
            root.path().join("x:y"),
            PathBuf::from("relative.txt"),
            PathBuf::from(r"\\server\share\file"),
        ] {
            assert!(Output::new(&path, &profile).is_err(), "{path:?}");
        }
        Ok(())
    }

    #[test]
    fn rejects_linked_files_and_folders_and_keeps_the_original() -> Result<()> {
        let (root, profile, dest) = example()?;
        let source = root.path().join("original");
        fs::write(&source, b"secret")?;
        let out = Output::new(&dest, &profile)?;
        fs::hard_link(&source, out.path())?;
        assert!(out.publish(6).is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read(&source)?, b"secret");
        let alias = root.path().join("alias");
        if let Err(e) = symlink_dir(dest.parent().unwrap(), &alias) {
            if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) {
                eprintln!("Windows does not grant symlink creation to this account.");
                return Ok(());
            }
            return Err(e);
        }
        assert!(Output::new(&alias.join("target"), &profile).is_err());
        let out = Output::new(&dest, &profile)?;
        symlink_file(&source, out.path())?;
        assert!(out.publish(6).is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read(&source)?, b"secret");
        assert_eq!(fs::read_dir(dest.parent().unwrap())?.count(), 0);
        let out = Output::new(&dest, &profile)?;
        fs::write(out.path(), b"other")?;
        symlink_file(&source, &dest)?;
        assert!(out.publish(5).is_err());
        assert_eq!(fs::read_link(&dest)?, source);
        assert_eq!(fs::read(&dest)?, b"secret");
        Ok(())
    }

    #[test]
    fn keeps_the_temporary_path_short_even_near_the_win32_boundary() -> Result<()> {
        let (root, profile, _) = example()?;
        let length = root.path().as_os_str().encode_wide().count();
        let base = root.path().join("t".repeat(224 - length - 1));
        fs::create_dir(&base)?;
        let dest = base.join("例.longextension");
        let out = Output::new(&dest, &profile)?;
        assert!(
            out.path().as_os_str().encode_wide().count() + ".crdownload".len() <= MAX_PATH_UNITS
        );
        fs::write(out.path(), b"")?;
        out.publish(0)?;
        assert_eq!(fs::metadata(dest)?.len(), 0);
        let deeper = base.join("more");
        fs::create_dir(&deeper)?;
        assert!(Output::new(&deeper.join("file.bin"), &profile).is_err());
        assert_eq!(fs::read_dir(deeper)?.count(), 0);
        Ok(())
    }

    #[test]
    fn parent_and_stage_cannot_be_redirected_during_a_save() -> Result<()> {
        let (root, profile, dest) = example()?;
        let out = Output::new(&dest, &profile)?;
        fs::write(out.path(), b"data")?;
        for path in [out.path().parent().unwrap(), dest.parent().unwrap()] {
            assert!(fs::rename(path, root.path().join("moved")).is_err());
        }
        out.publish(4)?;
        assert_eq!(fs::read(dest)?, b"data");
        Ok(())
    }

    #[test]
    fn refuses_missing_truncated_extra_or_oversized_bytes() -> Result<()> {
        let (_root, profile, dest) = example()?;
        assert!(Output::new(&dest, &profile)?.publish(0).is_err());
        for (actual, expected) in [(3, 4), (5, 4), (MAX_BYTES + 1, MAX_BYTES + 1)] {
            let out = Output::new(&dest, &profile)?;
            File::create_new(out.path())?.set_len(actual)?;
            assert!(out.publish(expected).is_err());
            assert!(!dest.exists());
        }
        assert_eq!(fs::read_dir(dest.parent().unwrap())?.count(), 0);
        Ok(())
    }

    #[test]
    fn rejects_a_still_open_writer_even_when_the_length_matches() -> Result<()> {
        let (_root, profile, dest) = example()?;
        let out = Output::new(&dest, &profile)?;
        let writer = File::create_new(out.path())?;
        writer.set_len(4)?;
        assert!(out.publish(4).is_err());
        drop(writer);
        assert!(!dest.exists());
        Ok(())
    }

    #[test]
    fn cancelling_removes_only_the_staged_file() -> Result<()> {
        let (_root, profile, dest) = example()?;
        let out = Output::new(&dest, &profile)?;
        let path = out.path().to_owned();
        let other = path.with_file_name("unrelated.bin");
        fs::write(&path, b"partial")?;
        fs::write(&other, b"keep")?;
        drop(out);
        assert!(!path.exists() && !dest.exists());
        assert_eq!(fs::read(other)?, b"keep");
        Ok(())
    }
}
