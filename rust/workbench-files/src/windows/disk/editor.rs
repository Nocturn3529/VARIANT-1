use super::super::version::{Permissions, Version};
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
        ConvertToAutoInheritPrivateObjectSecurity, DestroyPrivateObjectSecurity,
        GetKernelObjectSecurity, GetSecurityDescriptorLength, DACL_SECURITY_INFORMATION,
        GENERIC_MAPPING, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::*,
};

#[cfg(test)]
mod tests;

fn descriptor(file: &File) -> io::Result<Vec<u32>> {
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
    descriptor.truncate((used as usize).div_ceil(size_of::<u32>()));
    descriptor.shrink_to_fit();
    Ok(descriptor)
}

fn security(dir: &Folder, file: &File) -> io::Result<Permissions> {
    let raw = descriptor(file)?;
    // ReplaceFileW may mark previously implicit inherited entries. Compare the
    // OS conversion under the pinned parent, keeping the exact original for edits.
    let inherited = (|| {
        let (parent, id) = open(&dir.path, true, READ_CONTROL).ok()?;
        if id != dir.location.parent {
            return None;
        }
        let parent = descriptor(&parent).ok()?;
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ,
            GenericWrite: FILE_GENERIC_WRITE,
            GenericExecute: FILE_GENERIC_EXECUTE,
            GenericAll: FILE_ALL_ACCESS,
        };
        let mut result = ptr::null_mut();
        // The input descriptors are aligned buffers from GetKernelObjectSecurity.
        // Windows allocates the self-relative result and owns its release routine.
        unsafe {
            if ConvertToAutoInheritPrivateObjectSecurity(
                parent.as_ptr().cast_mut().cast(),
                raw.as_ptr().cast_mut().cast(),
                &mut result,
                ptr::null(),
                false,
                &mapping,
            ) == 0
                || result.is_null()
            {
                return None;
            }
            let size = GetSecurityDescriptorLength(result) as usize;
            let bytes =
                (size > 0).then(|| std::slice::from_raw_parts(result.cast::<u8>(), size).to_vec());
            DestroyPrivateObjectSecurity(&result);
            bytes
        }
    })();
    Ok(Permissions { raw, inherited })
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
        security: security(dir, file)?,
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
            || !security(dir, &file)?.same_access(&before.security)
        {
            return Err(io::Error::other(
                "The editor cannot preserve these file permissions.",
            ));
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        let staged = snapshot(dir, path, &file, id)?;
        if staged.content.as_ref() != bytes || !staged.security.same_access(&before.security) {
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
