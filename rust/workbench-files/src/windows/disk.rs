use super::{
    names::{attachment_path, drive, invalid, parts},
    records::{allowed, Page},
    Listing, Location, Node, BYTE_LIMIT,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::ERROR_NO_MORE_FILES,
    Storage::FileSystem::*,
    System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
};

mod editor;
pub use editor::{load_versioned, save};

fn changed() -> io::Error {
    io::Error::other("The file or project folder changed. Refresh the file list.")
}

fn text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(invalid)
}

fn local(letter: char) -> io::Result<PathBuf> {
    let root = format!("{letter}:\\");
    let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
    let drive = unsafe { GetDriveTypeW(wide.as_ptr()) };
    match drive {
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK => Ok(PathBuf::from(root)),
        _ => Err(invalid()),
    }
}

fn verify_path(file: &File, path: &Path) -> io::Result<()> {
    let mut buf = vec![0u16; 32768];
    let size = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    } as usize;
    if size == 0 || size >= buf.len() {
        return Err(invalid());
    }
    let final_path = String::from_utf16(&buf[..size]).map_err(|_| invalid())?;
    let name = final_path.strip_prefix(r"\\?\").ok_or_else(invalid)?;
    if !name.eq_ignore_ascii_case(text(path)?) {
        return Err(changed());
    }
    Ok(())
}

fn metadata(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn node(file: &File) -> io::Result<Node> {
    let mut info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let id = info.FileId.Identifier;
    if id == [0; 16] {
        return Err(invalid());
    }
    Ok(Node {
        volume: info.VolumeSerialNumber,
        id,
    })
}

fn open(path: &Path, folder: bool, access: u32) -> io::Result<(File, Node)> {
    let share = if folder {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    open_shared(path, folder, access, share)
}

fn open_shared(path: &Path, folder: bool, access: u32, share: u32) -> io::Result<(File, Node)> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | access)
        .share_mode(share)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)?;
    let info = metadata(&file)?;
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
        || !allowed(info.dwFileAttributes, folder)
        || (!folder && info.nNumberOfLinks != 1)
    {
        return Err(invalid());
    }
    verify_path(&file, path)?;
    let id = node(&file)?;
    Ok((file, id))
}

struct Folder {
    pins: Vec<File>,
    path: PathBuf,
    location: Location,
}

impl Folder {
    fn open(root: &Path, relative: &Path, access: u32) -> io::Result<Self> {
        let (letter, mut steps) = drive(text(root)?)?;
        let root_at = steps.len();
        steps.extend(parts(text(relative)?)?);
        Self::walk(letter, &steps, root_at, access)
    }

    fn walk(letter: char, steps: &[&str], root_at: usize, access: u32) -> io::Result<Self> {
        let mut path = local(letter)?;
        let mut pins = Vec::new();
        let mut base = None;
        for index in 0..=steps.len() {
            let last = index == steps.len();
            let access = if last { access } else { 0 };
            let (file, current) = open(&path, true, access)?;
            pins.push(file);
            if index == root_at {
                base = Some(current);
            }
            if last {
                return Ok(Self {
                    path,
                    pins,
                    location: Location {
                        root: base.ok_or_else(invalid)?,
                        parent: current,
                    },
                });
            }
            path.push(steps[index]);
        }
        Err(invalid())
    }

    fn directory(&self) -> io::Result<&File> {
        self.pins.last().ok_or_else(invalid)
    }

    fn check(&self) -> io::Result<()> {
        verify_path(self.directory()?, &self.path)?;
        if node(self.directory()?)? != self.location.parent {
            return Err(changed());
        }
        Ok(())
    }
}

pub fn pin_project(root: &Path) -> io::Result<(Node, Vec<File>)> {
    let folder = Folder::open(root, Path::new(""), 0)?;
    Ok((folder.location.root, folder.pins))
}

pub fn list(root: &Path, relative: &Path, expected: Option<Node>) -> io::Result<Listing> {
    let dir = Folder::open(root, relative, FILE_LIST_DIRECTORY)?;
    if expected.is_some_and(|n| n != dir.location.root) {
        return Err(changed());
    }
    let mut page = Page::default();
    let mut buf = vec![0u64; 8192];
    let mut class = FileIdExtdDirectoryRestartInfo;
    loop {
        buf.fill(0);
        let len = std::mem::size_of_val(&buf[..]);
        let result = unsafe {
            GetFileInformationByHandleEx(
                dir.directory()?.as_raw_handle(),
                class,
                buf.as_mut_ptr().cast(),
                len as u32,
            )
        };
        if result == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(err);
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len) };
        if !page.append(dir.location.parent.volume, bytes)? {
            break;
        }
        class = FileIdExtdDirectoryInfo;
    }
    dir.check()?;
    page.entries
        .sort_by_cached_key(|row| (!row.folder, row.name.to_lowercase()));
    Ok(Listing {
        path: relative.to_owned(),
        entries: page.entries,
        omitted: page.omitted,
        location: dir.location,
    })
}

pub fn load(root: &Path, relative: &Path, expected: Location, leaf: Node) -> io::Result<Vec<u8>> {
    let components = parts(text(relative)?)?;
    let name = components.last().ok_or_else(invalid)?;
    let dir = Folder::open(root, relative.parent().ok_or_else(invalid)?, 0)?;
    if dir.location != expected {
        return Err(changed());
    }
    read(&dir, name, Some(leaf), BYTE_LIMIT)
}

pub fn selected_attachment(
    root: &Path,
    parent: Node,
    name: &str,
    id: Node,
    limit: u64,
) -> io::Result<Vec<u8>> {
    let dir = Folder::open(root, Path::new(""), 0)?;
    if dir.location.parent != parent || parts(name)?.as_slice() != [name] {
        return Err(changed());
    }
    let path = dir.path.join(name);
    let (file, current) = open(&path, false, FILE_GENERIC_READ)?;
    if current != id {
        return Err(changed());
    }
    read_checked(&dir, &path, &file, current, limit, false)
}

pub fn attachment(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let (letter, mut steps) = attachment_path(text(path)?)?;
    let name = steps.pop().ok_or_else(invalid)?;
    let dir = Folder::walk(letter, &steps, steps.len(), 0)?;
    read(&dir, name, None, limit)
}

fn read(dir: &Folder, name: &str, expected: Option<Node>, limit: u64) -> io::Result<Vec<u8>> {
    let path = dir.path.join(name);
    let (file, id) = open(&path, false, FILE_GENERIC_READ)?;
    if expected.is_some_and(|leaf| leaf != id) {
        return Err(changed());
    }
    read_checked(dir, &path, &file, id, limit, expected.is_some())
}

fn read_checked(
    dir: &Folder,
    path: &Path,
    file: &File,
    id: Node,
    limit: u64,
    project: bool,
) -> io::Result<Vec<u8>> {
    let before = file.metadata()?;
    if before.len() > limit {
        return Err(io::Error::other(if project {
            "Choose a text file of 512 KiB or less."
        } else {
            "The file exceeds the attachment size limit."
        }));
    }
    let mut content = Vec::new();
    file.take(before.len().saturating_add(1))
        .read_to_end(&mut content)?;
    dir.check()?;
    verify_path(file, path)?;
    let after = file.metadata()?;
    if content.len() as u64 != before.len()
        || after.len() != before.len()
        || before.modified()? != after.modified()?
        || metadata(file)?.nNumberOfLinks != 1
        || node(file)? != id
    {
        return Err(changed());
    }
    Ok(content)
}
