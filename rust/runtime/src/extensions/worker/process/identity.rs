use serde_json::Value;
use std::path::Path;
use variant1_execution_hosts::Process;

pub(super) fn source_venv(packaged: bool, executable: Option<&Path>) -> bool {
    !packaged
        && executable.is_some_and(|path| {
            path.is_absolute() && path.ends_with("backend/.venv/Scripts/python.exe")
        })
}

pub(super) fn worker_pid(proc: &Process, reported: &Value, source_venv: bool) -> Option<u32> {
    verified(proc.pid(), reported, cfg!(windows) && source_venv, || {
        let members = proc.active_process_ids().ok()?;
        #[cfg(windows)]
        let members = {
            let pair = interpreter_pair(
                proc.pid(),
                &members,
                windows::child_image,
                windows::console_image,
            )?;
            if proc.active_process_ids().ok()? != members {
                return None;
            }
            pair
        };
        proc.try_wait().ok()?.is_none().then_some(members)
    })
}

#[cfg(any(windows, test))]
fn interpreter_pair(
    launcher: u32,
    members: &[u32],
    child_image: impl Fn(u32, u32) -> Option<std::path::PathBuf>,
    console_image: impl Fn() -> Option<std::path::PathBuf>,
) -> Option<Vec<u32>> {
    if !(2..=3).contains(&members.len()) || !members.contains(&launcher) {
        return None;
    }
    let mut interpreter = None;
    for &pid in members.iter().filter(|&&pid| pid != launcher) {
        let image = child_image(launcher, pid)?;
        if image.file_name()?.eq_ignore_ascii_case("python.exe") {
            if interpreter.replace(pid).is_some() {
                return None;
            }
        } else if members.len() != 3 || image != console_image()? {
            return None;
        }
    }
    Some(vec![launcher, interpreter?])
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::mem::size_of_val;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::PathBuf;
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_BASIC_INFORMATION,
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    pub(super) fn child_image(launcher: u32, pid: u32) -> Option<PathBuf> {
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return None;
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut info = PROCESS_BASIC_INFORMATION::default();
        let status = unsafe {
            NtQueryInformationProcess(
                handle.as_raw_handle(),
                ProcessBasicInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if status != 0 || info.InheritedFromUniqueProcessId != launcher as usize {
            return None;
        }
        let mut buf = vec![0; 32768];
        let mut size = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buf.as_mut_ptr(),
                &mut size,
            )
        };
        if ok == 0
            || size == 0
            || unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } != WAIT_TIMEOUT
        {
            return None;
        }
        PathBuf::from(OsString::from_wide(buf.get(..size as usize)?))
            .canonicalize()
            .ok()
    }

    pub(super) fn console_image() -> Option<PathBuf> {
        let mut buf = vec![0; 32768];
        let size = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if size == 0 || size >= buf.len() {
            return None;
        }
        PathBuf::from(OsString::from_wide(&buf[..size]))
            .join("conhost.exe")
            .canonicalize()
            .ok()
    }
}

fn verified(
    launcher: u32,
    reported: &Value,
    may_redirect: bool,
    live_job: impl FnOnce() -> Option<Vec<u32>>,
) -> Option<u32> {
    let pid = u32::try_from(reported.as_u64()?)
        .ok()
        .filter(|pid| *pid > 1)?;
    if pid == launcher {
        return Some(pid);
    }
    if !may_redirect {
        return None;
    }
    let members = live_job()?;
    (members.len() == 2 && members.contains(&launcher) && members.contains(&pid)).then_some(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_checkout_venv_can_admit_a_redirected_interpreter() {
        let root = std::env::current_dir().unwrap().join("Test folder 東京");
        let python = root.join("backend/.venv/Scripts/python.exe");
        assert!(source_venv(false, Some(&python)));
        assert!(!source_venv(true, Some(&python)));
        assert!(!source_venv(false, None));
        assert!(!source_venv(
            false,
            Some(Path::new("backend/.venv/Scripts/python.exe"))
        ));
        assert!(!source_venv(false, Some(&root.join("python.exe"))));
        assert!(!source_venv(
            false,
            Some(&root.join("backend/.venv/bin/python"))
        ));
        assert!(!source_venv(
            true,
            Some(&root.join("bin/variant1-worker.exe"))
        ));
    }

    #[test]
    fn direct_launches_require_the_exact_pid_without_querying_the_job() {
        for may_redirect in [false, true] {
            assert_eq!(
                verified(41, &json!(41), may_redirect, || unreachable!()),
                Some(41)
            );
        }
        assert_eq!(verified(41, &json!(42), false, || unreachable!()), None);
        for invalid in [
            json!(null),
            json!(true),
            json!("42"),
            json!(-1),
            json!(0),
            json!(1),
            json!(42.0),
            json!(4_294_967_338u64),
        ] {
            assert_eq!(verified(41, &invalid, true, || unreachable!()), None);
        }
    }

    #[test]
    fn only_a_verified_console_can_accompany_the_redirected_interpreter() {
        let image = |owner, pid| match (owner, pid) {
            (41, 42 | 46) => Some(Path::new("python/python.exe").to_owned()),
            (41, 43) => Some(Path::new("system/conhost.exe").to_owned()),
            (41, 44) => Some(Path::new("other/conhost.exe").to_owned()),
            _ => None,
        };
        let system = || Some(Path::new("system/conhost.exe").to_owned());
        let check = |members: &[u32], pid| {
            verified(41, &json!(pid), true, || {
                interpreter_pair(41, members, image, system)
            })
        };
        assert_eq!(check(&[41, 42], 42), Some(42));
        assert_eq!(check(&[43, 41, 42], 42), Some(42));
        assert_eq!(check(&[41, 42, 43], 43), None);
        for members in [
            &[41, 42, 44][..],
            &[41, 42, 45],
            &[41, 42, 46],
            &[41, 42, 43, 44],
            &[41, 43],
            &[42, 43],
        ] {
            assert_eq!(check(members, 42), None);
        }
        assert!(interpreter_pair(41, &[41, 42, 43], image, || None).is_none());
    }

    #[test]
    fn a_redirector_reports_its_only_interpreter_in_the_same_live_job() {
        let actual = |members| verified(41, &json!(42), true, || members);
        for members in [vec![41, 42], vec![42, 41]] {
            assert_eq!(actual(Some(members)), Some(42));
        }
        assert_eq!(actual(None), None);
        for members in [
            vec![],
            vec![41],
            vec![42],
            vec![41, 41],
            vec![42, 42],
            vec![41, 43],
            vec![43, 42],
            vec![41, 42, 43],
        ] {
            assert_eq!(actual(Some(members)), None);
        }
    }
}
