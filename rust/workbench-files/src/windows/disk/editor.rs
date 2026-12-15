use super::super::version::Version;
use super::{
    allowed, changed, invalid, metadata, node, open, open_shared, parts, read_checked, text,
    verify_path, Folder, Location, Node, BYTE_LIMIT,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Seek, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Security::{
        GetKernelObjectSecurity, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::*,
};

#[cfg(test)]
mod tests;

fn security(file: &File) -> io::Result<Vec<u8>> {
    let mut descriptor = vec![0u32; 32768];
    let size = std::mem::size_of_val(descriptor.as_slice()) as u32;
    let mut used = 0;
    if unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            size,
            &mut used,
        )
    } == 0
        || used == 0
        || used > size
    {
        return Err(io::Error::other("Could not check the file permissions."));
    }
    Ok(descriptor
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .take(used as usize)
        .collect())
}

fn target(root: &Path, relative: &Path, expected: Location) -> io::Result<(Folder, PathBuf)> {
    let components = parts(text(relative)?)?;
    let name = components.last().ok_or_else(invalid)?;
    let dir = Folder::open(root, relative.parent().ok_or_else(invalid)?, 0)?;
    if dir.location != expected {
        return Err(changed());
    }
    let path = dir.path.join(name);
    Ok((dir, path))
}

fn snapshot(dir: &Folder, path: &Path, mut file: &File, id: Node) -> io::Result<Version> {
    file.rewind()?;
    let content = read_checked(dir, path, file, id, BYTE_LIMIT, true)?;
    let meta = file.metadata()?;
    let info = metadata(file)?;
    if !allowed(info.dwFileAttributes, false) || info.nNumberOfLinks != 1 {
        return Err(changed());
    }
    Ok(Version {
        folder: dir.location,
        node: id,
        path: path.to_path_buf(),
        created: meta.created()?,
        modified: meta.modified()?,
        attributes: info.dwFileAttributes,
        security: security(file)?,
        content: content.into(),
    })
}

pub fn load_versioned(
    root: &Path,
    relative: &Path,
    expected: Location,
    leaf: Node,
) -> io::Result<(Vec<u8>, Version)> {
    let (dir, path) = target(root, relative, expected)?;
    let (file, id) = open(&path, false, FILE_GENERIC_READ)?;
    if id != leaf {
        return Err(changed());
    }
    let version = snapshot(&dir, &path, &file, id)?;
    Ok((version.content.to_vec(), version))
}

fn dispose(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn wide(path: &Path) -> Vec<u16> {
    let mut out: Vec<_> = r"\\?\".encode_utf16().collect();
    out.extend(path.as_os_str().encode_wide());
    out.push(0);
    out
}

fn stage(dir: &Folder, path: &Path, before: &Version, bytes: &[u8]) -> io::Result<(File, Node)> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .create_new(true)
        .open(path)?;
    let prepared = (|| {
        let id = node(&file)?;
        let info = metadata(&file)?;
        verify_path(&file, path)?;
        if !allowed(info.dwFileAttributes, false)
            || info.nNumberOfLinks != 1
            || info.dwFileAttributes & FILE_ATTRIBUTE_ENCRYPTED != 0
            || security(&file)? != before.security
        {
            return Err(io::Error::other(
                "The editor cannot preserve these file permissions.",
            ));
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        let staged = snapshot(dir, path, &file, id)?;
        if staged.content.as_ref() != bytes || staged.security != before.security {
            return Err(changed());
        }
        Ok(id)
    })();
    match prepared {
        Ok(id) => Ok((file, id)),
        Err(error) => {
            dispose(&file)?;
            Err(error)
        }
    }
}

pub fn save(
    root: &Path,
    relative: &Path,
    expected: Location,
    before: &Version,
    bytes: &[u8],
) -> io::Result<Version> {
    let (dir, path) = target(root, relative, expected)?;
    let (original, id) = open_shared(
        &path,
        false,
        FILE_GENERIC_READ | FILE_WRITE_DATA | DELETE,
        FILE_SHARE_READ | FILE_SHARE_DELETE,
    )?;
    if before.node != id || before.folder != expected || before.path != path {
        return Err(changed());
    }
    if before.attributes
        & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_SYSTEM)
        != 0
    {
        return Err(io::Error::other("This file cannot be safely replaced."));
    }
    before.check(&snapshot(&dir, &path, &original, id)?, bytes)?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| io::Error::other("Could not prepare the save."))?;
    let temp_name = format!(".variant1-{:032x}.tmp", u128::from_le_bytes(random));
    let temp = dir.path.join(&temp_name);
    let backup = dir.path.join(format!("{temp_name}.original"));
    let dest = wide(&path);
    let source = wide(&temp);
    let prior = wide(&backup);
    let (file, staged) = stage(&dir, &temp, before, bytes)?;
    let check = (|| {
        if backup.try_exists()? {
            return Err(changed());
        }
        before.check(&snapshot(&dir, &path, &original, id)?, bytes)?;
        verify_path(&file, &temp)?;
        dir.check()
    })();
    if let Err(error) = check {
        dispose(&file)?;
        return Err(error);
    }
    drop(file);
    let replaced = unsafe {
        ReplaceFileW(
            dest.as_ptr(),
            source.as_ptr(),
            prior.as_ptr(),
            0,
            ptr::null(),
            ptr::null(),
        )
    };
    drop(original);
    let uncertain = || {
        io::Error::other(format!(
        "Could not confirm the save. Check the file and any {temp_name} or {temp_name}.original beside it before trying again."
    ))
    };
    if replaced == 0 {
        return Err(uncertain());
    }
    (|| {
        let (published, new_id) = open(&path, false, FILE_GENERIC_READ)?;
        let result = snapshot(&dir, &path, &published, new_id)?;
        if !before.published(&result, staged, bytes) {
            return Err(changed());
        }
        let (old, old_id) = open(&backup, false, FILE_GENERIC_READ | DELETE)?;
        if old_id != id
            || read_checked(&dir, &backup, &old, id, BYTE_LIMIT, true)? != before.content.as_ref()
        {
            return Err(changed());
        }
        dispose(&old)?;
        Ok(result)
    })()
    .map_err(|_: io::Error| uncertain())
}
