use std::path::Path;

struct Process<'a> {
    pid: u32,
    created: u64,
    image: &'a Path,
}

fn redirected(expected: &Path, launcher: &Process<'_>, child: &Process<'_>, parent: u32) -> bool {
    launcher.pid > 1
        && child.pid > 1
        && child.pid != launcher.pid
        && parent == launcher.pid
        && launcher.created != 0
        && child.created >= launcher.created
        && expected.is_absolute()
        && expected.ends_with("backend/.venv/Scripts/python.exe")
        && launcher.image == expected
        && child.image.is_absolute()
        && child.image != expected
        && child
            .image
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("python.exe"))
}

#[cfg(windows)]
pub use system::{venv_child, VenvChild};

#[cfg(windows)]
mod system {
    use super::{redirected, Process};
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::{
        Foundation::{FILETIME, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            },
        },
    };

    #[derive(Debug)]
    pub struct VenvChild {
        launcher: OwnedHandle,
        server: OwnedHandle,
    }

    impl VenvChild {
        pub fn is_live(&self) -> bool {
            unsafe {
                WaitForSingleObject(self.launcher.as_raw_handle(), 0) == WAIT_TIMEOUT
                    && WaitForSingleObject(self.server.as_raw_handle(), 0) == WAIT_TIMEOUT
            }
        }

        pub fn exited(&self) -> bool {
            unsafe { WaitForSingleObject(self.server.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        }
    }

    fn open(pid: u32) -> Option<OwnedHandle> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn created(handle: &OwnedHandle) -> Option<u64> {
        let mut creation = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(
                handle.as_raw_handle(),
                &mut creation,
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
            )
        };
        (ok != 0).then_some(
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime),
        )
    }

    fn image(handle: &OwnedHandle) -> Option<PathBuf> {
        let mut name = vec![0u16; 32768];
        let mut size = name.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle.as_raw_handle(),
                PROCESS_NAME_WIN32,
                name.as_mut_ptr(),
                &mut size,
            )
        };
        if ok == 0 || size == 0 {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(name.get(..size as usize)?));
        path.canonicalize().ok()
    }

    fn parent(pid: u32) -> Option<u32> {
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return None;
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        while next != 0 {
            if entry.th32ProcessID == pid {
                return Some(entry.th32ParentProcessID);
            }
            next = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        None
    }

    pub fn venv_child(launcher: u32, server: u32, expected_launcher: &Path) -> Option<VenvChild> {
        if launcher <= 1
            || server <= 1
            || launcher == server
            || !expected_launcher.is_absolute()
            || !expected_launcher.ends_with("backend/.venv/Scripts/python.exe")
        {
            return None;
        }
        let expected = expected_launcher.canonicalize().ok()?;
        let pair = VenvChild {
            launcher: open(launcher)?,
            server: open(server)?,
        };
        let host = Process {
            pid: launcher,
            created: created(&pair.launcher)?,
            image: &image(&pair.launcher)?,
        };
        let python = Process {
            pid: server,
            created: created(&pair.server)?,
            image: &image(&pair.server)?,
        };
        (redirected(&expected, &host, &python, parent(server)?) && pair.is_live()).then_some(pair)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_checkout_launcher_can_report_its_live_python_child() {
        let directory = tempfile::tempdir().unwrap();
        let expected = directory
            .path()
            .join("project/backend/.venv/Scripts/python.exe");
        let host = Process {
            pid: 42,
            created: 123,
            image: &expected,
        };
        let exe = directory.path().join("python/python.exe");
        let child = Process {
            pid: 79,
            created: 124,
            image: &exe,
        };
        assert!(redirected(&expected, &host, &child, 42));
        for parent in [0, 1, 41, 79] {
            assert!(!redirected(&expected, &host, &child, parent));
        }
        for bad in [
            Process { pid: 42, ..child },
            Process { pid: 1, ..child },
            Process {
                created: 122,
                ..child
            },
            Process {
                image: &expected,
                ..child
            },
            Process {
                image: Path::new("python.exe"),
                ..child
            },
            Process {
                image: &directory.path().join("other.exe"),
                ..child
            },
        ] {
            assert!(!redirected(&expected, &host, &bad, 42));
        }
        for image in [
            directory
                .path()
                .join("another/backend/.venv/Scripts/python.exe"),
            directory.path().join(".venv/Scripts/python.exe"),
        ] {
            let other = Process {
                image: &image,
                ..host
            };
            assert!(!redirected(&expected, &other, &child, 42));
            if !image.ends_with("backend/.venv/Scripts/python.exe") {
                assert!(!redirected(&image, &other, &child, 42));
            }
        }
    }
}
