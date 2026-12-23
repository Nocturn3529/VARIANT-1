use serde_json::{json, Value};
use std::io;
use variant1_execution_hosts::Process;

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn sample(pid: u32) -> io::Result<Value> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    let mut scale = libc::mach_timebase_info_data_t { numer: 0, denom: 0 };
    if unsafe { libc::mach_timebase_info(&mut scale) } != libc::KERN_SUCCESS || scale.denom == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let seconds = scale.numer as f64 / scale.denom as f64 / 1_000_000_000.;
    Ok(
        json!({"pid":pid,"rss_bytes":info.pti_resident_size,"virtual_bytes":info.pti_virtual_size,
        "cpu_user_s":info.pti_total_user as f64*seconds,"cpu_system_s":info.pti_total_system as f64*seconds,
        "threads":info.pti_threadnum.max(0)}),
    )
}

#[cfg(target_os = "linux")]
fn sample(pid: u32) -> io::Result<Value> {
    let bytes = std::fs::read(format!("/proc/{pid}/stat"))?;
    let tail = bytes.rsplit(|&c| c == b')').next().unwrap_or_default();
    let fields = std::str::from_utf8(tail)
        .map_err(|_| io::ErrorKind::InvalidData)?
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    let field = |i: usize| {
        fields
            .get(i)
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(io::ErrorKind::InvalidData)
    };
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if ticks <= 0 || page <= 0 || matches!(fields.first(), Some(&"Z" | &"X" | &"x")) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(
        json!({"pid":pid,"rss_bytes":field(21)?.saturating_mul(page as u64),"virtual_bytes":field(20)?,
        "cpu_user_s":field(11)? as f64/ticks as f64,"cpu_system_s":field(12)? as f64/ticks as f64,"threads":field(17)?}),
    )
}

#[cfg(windows)]
fn sample(pid: u32) -> io::Result<Value> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    let [mut created, mut exit, mut system, mut user] = [FILETIME::default(); 4];
    if unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), &mut memory, size) } == 0
        || unsafe {
            GetProcessTimes(
                process.as_raw_handle(),
                &mut created,
                &mut exit,
                &mut system,
                &mut user,
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let seconds = |t: FILETIME| {
        ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64 / 10_000_000.
    };
    Ok(
        json!({"pid":pid,"rss_bytes":memory.WorkingSetSize,"virtual_bytes":memory.PagefileUsage,
        "cpu_user_s":seconds(user),"cpu_system_s":seconds(system)}),
    )
}

pub(super) fn measure(owner: &Process, pid: u32) -> Option<(Value, Value)> {
    if owner.try_wait().ok()?.is_some() {
        return None;
    }
    let members = owner.active_process_ids();
    if pid != owner.pid() && !members.as_ref().is_ok_and(|ids| ids.contains(&pid)) {
        return None;
    }
    let interpreter = sample(pid).ok()?;
    let mut sum = interpreter["rss_bytes"].as_u64()?;
    let mut count = 1;
    let mut complete = false;
    if let Ok(ids) = members {
        if !ids.contains(&pid) {
            return None;
        }
        complete = true;
        for &id in &ids {
            if id == pid {
                continue;
            }
            if let Some(rss) = sample(id).ok().and_then(|v| v["rss_bytes"].as_u64()) {
                sum = sum.saturating_add(rss);
                count += 1;
            } else {
                complete = false;
            }
        }
        let latest = owner.active_process_ids();
        if pid != owner.pid() && !latest.as_ref().is_ok_and(|ids| ids.contains(&pid)) {
            return None;
        }
        complete &= latest.is_ok_and(|latest| latest == ids);
    }
    if owner.try_wait().ok()?.is_some() {
        return None;
    }
    Some((
        interpreter,
        json!({"rss_bytes":sum,"processes":count,"complete":complete}),
    ))
}
