#[cfg(target_os = "linux")]
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use sysinfo::System;

#[cfg(target_os = "macos")]
pub fn birth(pid: u32) -> io::Result<f64> {
    let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let received = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            data.as_mut_ptr().cast(),
            size,
        )
    };
    if received != size {
        let error = io::Error::last_os_error();
        return Err(if error.raw_os_error() == Some(libc::ESRCH) {
            io::ErrorKind::NotFound.into()
        } else {
            error
        });
    }
    let data = unsafe { data.assume_init() };
    if data.pbi_pid != pid || data.pbi_status == libc::SZOMB {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(data.pbi_start_tvsec as f64 + data.pbi_start_tvusec as f64 / 1_000_000.0)
}

#[cfg(target_os = "linux")]
pub fn birth(pid: u32) -> io::Result<f64> {
    use std::sync::OnceLock;
    static CLOCK: OnceLock<(u64, u64)> = OnceLock::new();
    let (boot, frequency) = *CLOCK.get_or_init(|| {
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        (System::boot_time(), hz.max(0) as u64)
    });
    if frequency == 0 || boot == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let raw = fs::read(format!("/proc/{pid}/stat"))?;
    let tail = raw.rsplit(|&b| b == b')').next().unwrap_or_default();
    let mut fields = std::str::from_utf8(tail)
        .map_err(|_| io::ErrorKind::InvalidData)?
        .split_ascii_whitespace();
    if matches!(fields.next(), Some("Z" | "X" | "x")) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let ticks: u64 = fields
        .nth(18)
        .and_then(|s| s.parse().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(boot as f64 + ticks as f64 / frequency as f64)
}

#[cfg(windows)]
pub fn birth(pid: u32) -> io::Result<f64> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return Err(
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                io::ErrorKind::NotFound.into()
            } else {
                error
            },
        );
    }
    let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    let ok = unsafe { GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user) };
    let error = io::Error::last_os_error();
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return Err(error);
    }
    if exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let ticks = (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
    let epoch = ticks
        .checked_sub(116_444_736_000_000_000)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(epoch as f64 / 10_000_000.0)
}
