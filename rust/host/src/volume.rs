use anyhow::Result;
use std::path::Path;

#[derive(Default)]
pub struct Space {
    pub total: u64,
    pub free: u64,
    pub available: u64,
}

#[cfg(unix)]
pub fn space(path: &Path) -> Result<Space> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stats = unsafe { stats.assume_init() };
    let bytes =
        |blocks: u128| (blocks * u128::from(stats.f_frsize)).min(u128::from(u64::MAX)) as u64;
    Ok(Space {
        total: bytes(stats.f_blocks.into()),
        free: bytes(stats.f_bfree.into()),
        available: bytes(stats.f_bavail.into()),
    })
}

#[cfg(windows)]
pub fn space(path: &Path) -> Result<Space> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = Space::default();
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut bytes.available,
            &mut bytes.total,
            &mut bytes.free,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(bytes)
}
