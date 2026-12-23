use crate::{invalid, JobLimits, SpawnError, SpawnSpec, Stream, Transport};
use std::ffi::c_void;
use std::io;
use std::mem::{size_of, size_of_val, transmute};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{addr_of, null, null_mut};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::core::{s, w};
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{
    SetHandleInformation, ERROR_BROKEN_PIPE, ERROR_CALL_NOT_IMPLEMENTED, ERROR_MORE_DATA,
    ERROR_NOT_READY, ERROR_NOT_SUPPORTED, ERROR_NO_DATA, ERROR_NO_SYSTEM_RESOURCES,
    ERROR_PIPE_NOT_CONNECTED, E_NOTIMPL, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, COORD, HPCON};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
    JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Pipes::{CreatePipe, SetNamedPipeHandleState, PIPE_NOWAIT};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, PROCESS_BASIC_INFORMATION,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn environment(spec: &SpawnSpec) -> Vec<u16> {
    let mut entries = spec.env.iter().collect::<Vec<_>>();
    entries.sort_by_cached_key(|(key, _)| key.to_uppercase());
    let mut block = Vec::new();
    for (key, value) in entries {
        block.extend(key.encode_utf16());
        block.push('=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn append_arg(line: &mut String, arg: &str) {
    let quoted = arg.is_empty() || arg.contains([' ', '\t']);
    if quoted {
        line.push('"');
    }
    let mut slashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                line.extend(std::iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        line.push(ch);
    }
    if quoted {
        line.extend(std::iter::repeat_n('\\', slashes));
        line.push('"');
    }
}

fn command_line(spec: &SpawnSpec) -> io::Result<Vec<u16>> {
    let program = &spec.argv[0];
    if spec.shell {
        let mut system = vec![0u16; 32768];
        let len = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let path = String::from_utf16(
            system
                .get(..len)
                .ok_or_else(|| invalid("system path too long"))?,
        )
        .map_err(|_| invalid("invalid system path"))?;
        return Ok(wide(&format!(r#""{path}\cmd.exe" /d /s /c "{program}""#)));
    }
    let name = program.trim_end_matches([' ', '.']).to_ascii_lowercase();
    if program.contains('"') || name.ends_with(".bat") || name.ends_with(".cmd") {
        return Err(invalid(
            "expected an executable, use an explicit shell for batch files",
        ));
    }
    let mut line = String::new();
    for arg in &spec.argv {
        if !line.is_empty() {
            line.push(' ');
        }
        append_arg(&mut line, arg);
    }
    Ok(wide(&line))
}

fn owned_job(request: JobLimits) -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if request.max_processes > 0 {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        limits.BasicLimitInformation.ActiveProcessLimit = request.max_processes;
    }
    if request.process_memory_bytes > 0 {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = usize::try_from(request.process_memory_bytes)
            .map_err(|_| invalid("process memory limit exceeds address space"))?;
    }
    if request.job_memory_bytes > 0 {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.JobMemoryLimit = usize::try_from(request.job_memory_bytes)
            .map_err(|_| invalid("job memory limit exceeds address space"))?;
    }
    check(unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            addr_of!(limits).cast(),
            size_of_val(&limits) as u32,
        )
    })?;
    if request.cpu_percent > 0 {
        let cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                CpuRate: request.cpu_percent.min(100) * 100,
            },
        };
        check(unsafe {
            SetInformationJobObject(
                raw,
                JobObjectCpuRateControlInformation,
                addr_of!(cpu).cast(),
                size_of_val(&cpu) as u32,
            )
        })?;
    }
    Ok(job)
}

fn pipe(parent_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    check(unsafe { CreatePipe(&mut read, &mut write, null(), 65536) })?;
    let read = unsafe { OwnedHandle::from_raw_handle(read) };
    let write = unsafe { OwnedHandle::from_raw_handle(write) };
    let (parent, child) = if parent_reads {
        (read, write)
    } else {
        (write, read)
    };
    check(unsafe {
        SetNamedPipeHandleState(parent.as_raw_handle(), &PIPE_NOWAIT, null(), null())
    })?;
    Ok((parent, child))
}

type Export = unsafe extern "system" fn() -> isize;
type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> i32;
type Close = unsafe extern "system" fn(HPCON);

struct ConPtyApi {
    create: Create,
    resize: Resize,
    close: Close,
}

impl ConPtyApi {
    fn load() -> Option<Self> {
        unsafe {
            let module = GetModuleHandleW(w!("kernel32.dll"));
            if module.is_null() {
                return None;
            }
            Some(Self {
                create: transmute::<Export, Create>(GetProcAddress(
                    module,
                    s!("CreatePseudoConsole"),
                )?),
                resize: transmute::<Export, Resize>(GetProcAddress(
                    module,
                    s!("ResizePseudoConsole"),
                )?),
                close: transmute::<Export, Close>(GetProcAddress(
                    module,
                    s!("ClosePseudoConsole"),
                )?),
            })
        }
    }
}

pub(crate) fn pty_available() -> bool {
    ConPtyApi::load().is_some()
}

fn dimensions(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols as i16,
        Y: rows as i16,
    }
}

fn hresult(code: i32) -> io::Result<()> {
    if code < 0 {
        Err(io::Error::other(format!(
            "ConPTY failed with HRESULT {code:#010x}"
        )))
    } else {
        Ok(())
    }
}

struct Console {
    api: ConPtyApi,
    handle: HPCON,
    closing: Option<JoinHandle<()>>,
}

fn console_allocation(code: i32, handle: HPCON) -> Result<(), SpawnError> {
    hresult(code).map_err(|error| {
        let unavailable = code == E_NOTIMPL
            || [
                ERROR_CALL_NOT_IMPLEMENTED,
                ERROR_NOT_SUPPORTED,
                ERROR_NO_SYSTEM_RESOURCES,
                ERROR_NOT_READY,
            ]
            .into_iter()
            .any(|reason| code as u32 == (0x8007_0000 | reason));
        if handle == 0 && unavailable {
            SpawnError::PtyUnavailable(error)
        } else {
            SpawnError::Failed(error)
        }
    })?;
    if handle == 0 {
        return Err(io::Error::other("ConPTY returned an invalid handle").into());
    }
    Ok(())
}

impl Console {
    fn new(spec: &SpawnSpec, stdin: HANDLE, stdout: HANDLE) -> Result<Self, SpawnError> {
        let api = ConPtyApi::load()
            .ok_or_else(|| SpawnError::PtyUnavailable(io::ErrorKind::Unsupported.into()))?;
        let mut handle = 0;
        let code = unsafe {
            (api.create)(
                dimensions(spec.cols, spec.rows),
                stdin,
                stdout,
                0,
                &mut handle,
            )
        };
        console_allocation(code, handle)?;
        Ok(Self {
            api,
            handle,
            closing: None,
        })
    }

    fn finish_output(&mut self) -> io::Result<()> {
        if self.closing.is_none() {
            let (close, handle) = (self.api.close, self.handle);
            self.closing = Some(thread::Builder::new().spawn(move || unsafe { close(handle) })?);
        }
        Ok(())
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some(closing) = self.closing.take() {
            let _ = closing.join();
        } else {
            unsafe { (self.api.close)(self.handle) };
        }
    }
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = vec![0usize; size.div_ceil(size_of::<usize>())];
        check(unsafe {
            InitializeProcThreadAttributeList(data.as_mut_ptr().cast(), 2, 0, &mut size)
        })?;
        Ok(Self(data))
    }

    fn set(&mut self, key: u32, value: *const c_void, size: usize) -> io::Result<()> {
        check(unsafe {
            UpdateProcThreadAttribute(
                self.0.as_mut_ptr().cast(),
                0,
                key as usize,
                value,
                size,
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn ignores_ctrl_c() -> bool {
    let mut info = PROCESS_BASIC_INFORMATION::default();
    unsafe {
        let status = NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            null_mut(),
        );
        if status != 0 || info.PebBaseAddress.is_null() {
            return false;
        }
        let parameters = (*info.PebBaseAddress).ProcessParameters;
        if parameters.is_null() {
            return false;
        }
        let console_flags = addr_of!((*parameters).Reserved2[1]).cast::<u32>();
        console_flags.read_volatile() & 1 != 0
    }
}

struct Channels {
    input: Mutex<Option<OwnedHandle>>,
    output: OwnedHandle,
    error: Option<OwnedHandle>,
    console: Option<Mutex<Console>>,
}

pub(crate) struct Child {
    job: OwnedHandle,
    process: OwnedHandle,
    pid: u32,
    channels: Channels,
}

impl Child {
    pub(crate) fn spawn(spec: &SpawnSpec, limits: JobLimits) -> Result<Self, SpawnError> {
        let mut command = command_line(spec)?;
        let cwd = wide(&spec.cwd);
        let env = environment(spec);
        let (input, stdin) = pipe(false)?;
        let (output, stdout) = pipe(true)?;
        let (error, stderr) = if spec.transport == Transport::Pipe {
            let (parent, child) = pipe(true)?;
            (Some(parent), Some(child))
        } else {
            (None, None)
        };
        let handles = [
            stdin.as_raw_handle(),
            stdout.as_raw_handle(),
            stderr.as_ref().unwrap_or(&stdout).as_raw_handle(),
        ];
        let console = if spec.transport == Transport::Pty {
            Some(Console::new(spec, handles[0], handles[1])?)
        } else {
            None
        };
        let hpc = console.as_ref().map(|pty| pty.handle);
        let channels = Channels {
            input: Mutex::new(Some(input)),
            output,
            error,
            console: console.map(Mutex::new),
        };
        let job = owned_job(limits)?;
        let job_handle = job.as_raw_handle();
        let mut attributes = Attributes::new()?;
        attributes.set(
            PROC_THREAD_ATTRIBUTE_JOB_LIST,
            addr_of!(job_handle).cast(),
            size_of::<HANDLE>(),
        )?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        let mut flags =
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
        static SPAWN_LOCK: Mutex<()> = Mutex::new(());
        let guard = lock(&SPAWN_LOCK);
        if let Some(handle) = hpc {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                handle as *const c_void,
                size_of::<HPCON>(),
            )?;
        } else {
            let inherited = if stderr.is_some() {
                &handles[..]
            } else {
                &handles[..2]
            };
            for &handle in inherited {
                check(unsafe {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
                })?;
            }
            attributes.set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                inherited.as_ptr().cast(),
                size_of_val(inherited),
            )?;
            startup.StartupInfo.hStdInput = handles[0];
            startup.StartupInfo.hStdOutput = handles[1];
            startup.StartupInfo.hStdError = handles[2];
            flags |= CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        }
        startup.lpAttributeList = attributes.0.as_mut_ptr().cast();
        let mut info = PROCESS_INFORMATION::default();
        let restore_ignore = hpc.is_some() && ignores_ctrl_c();
        if restore_ignore {
            check(unsafe { SetConsoleCtrlHandler(None, 0) })?;
        }
        let created = check(unsafe {
            CreateProcessW(
                null(),
                command.as_mut_ptr(),
                null(),
                null(),
                hpc.is_none().into(),
                flags,
                env.as_ptr().cast(),
                cwd.as_ptr(),
                addr_of!(startup).cast(),
                &mut info,
            )
        });
        let restored = if restore_ignore {
            check(unsafe { SetConsoleCtrlHandler(None, 1) })
        } else {
            Ok(())
        };
        drop(attributes);
        drop((stdin, stdout, stderr, guard));
        created?;
        let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
        let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
        restored?;
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self {
            job,
            process,
            pid: info.dwProcessId,
            channels,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<i64>> {
        let process = self.process.as_raw_handle();
        match unsafe { WaitForSingleObject(process, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut exit = 0;
                check(unsafe { GetExitCodeProcess(process, &mut exit) })?;
                Ok(Some(exit.into()))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn active_process_count(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        check(unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        })?;
        Ok(info.ActiveProcesses)
    }

    pub(crate) fn active_process_ids(&self) -> io::Result<Vec<u32>> {
        const HEADER: usize = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            / size_of::<usize>();
        let mut capacity = 16;
        while capacity <= 1 << 20 {
            let mut buffer = vec![0usize; HEADER + capacity];
            let success = unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(buffer.as_slice()) as u32,
                    null_mut(),
                )
            };
            if success == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(error);
                }
            } else {
                let info = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
                let count = info.NumberOfProcessIdsInList as usize;
                if count <= capacity && info.NumberOfAssignedProcesses as usize <= count {
                    return buffer[HEADER..HEADER + count]
                        .iter()
                        .map(|&pid| {
                            u32::try_from(pid).map_err(|_| invalid("invalid Job process ID"))
                        })
                        .collect();
                }
            }
            capacity *= 2;
        }
        Err(invalid("Job process list did not stabilize"))
    }

    pub(crate) fn read(&self, stream: Stream, buf: &mut [u8]) -> io::Result<usize> {
        let handle = match stream {
            Stream::Stdout | Stream::Terminal => &self.channels.output,
            Stream::Stderr => self
                .channels
                .error
                .as_ref()
                .ok_or_else(|| invalid("no stderr"))?,
        };
        let mut count = 0;
        let read = unsafe {
            ReadFile(
                handle.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut count,
                null_mut(),
            )
        };
        if read != 0 {
            return Ok(count as usize);
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error().map(|code| code as u32) {
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            Some(ERROR_NO_DATA) => {
                if let Some(console) = &self.channels.console {
                    if self.try_wait()?.is_some() && self.active_process_count()? == 0 {
                        lock(console).finish_output()?;
                    }
                }
                Err(io::ErrorKind::WouldBlock.into())
            }
            _ => Err(err),
        }
    }

    pub(crate) fn write(&self, buf: &[u8]) -> io::Result<usize> {
        let input = lock(&self.channels.input);
        let handle = input.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        let mut count = 0;
        let result = check(unsafe {
            WriteFile(
                handle.as_raw_handle(),
                buf.as_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut count,
                null_mut(),
            )
        });
        if let Err(err) = result {
            return match err.raw_os_error().map(|code| code as u32) {
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => {
                    Err(io::ErrorKind::BrokenPipe.into())
                }
                _ => Err(err),
            };
        }
        if count == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(count as usize)
    }

    pub(crate) fn close_input(&self) -> io::Result<()> {
        lock(&self.channels.input).take();
        Ok(())
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<bool> {
        let Some(console) = &self.channels.console else {
            return Ok(false);
        };
        let console = lock(console);
        if console.closing.is_some() {
            return Ok(false);
        }
        hresult(unsafe { (console.api.resize)(console.handle, dimensions(cols, rows)) })?;
        Ok(true)
    }

    pub(crate) fn interrupt(&self) -> io::Result<bool> {
        if self.channels.console.is_none() {
            return Ok(false);
        }
        match self.write(b"\x03") {
            Ok(count) => Ok(count == 1),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe
                ) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn terminate(&self, force: bool) -> io::Result<()> {
        check(unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) })?;
        if force {
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.try_wait()?.is_none() || self.active_process_count()? != 0 {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unallocated_unsupported_or_exhausted_consoles_are_optional() {
        for code in [E_NOTIMPL, 0x80070032u32 as i32, 0x800705aau32 as i32] {
            assert!(matches!(
                console_allocation(code, 0),
                Err(SpawnError::PtyUnavailable(_))
            ));
            assert!(matches!(
                console_allocation(code, 1),
                Err(SpawnError::Failed(_))
            ));
        }
        for code in [
            0,
            0x80070005u32 as i32,
            0x80070057u32 as i32,
            0x80004005u32 as i32,
        ] {
            assert!(matches!(
                console_allocation(code, 0),
                Err(SpawnError::Failed(_))
            ));
        }
        assert!(console_allocation(0, 1).is_ok());
    }

    #[test]
    fn job_caps_are_opt_in_and_kill_on_close_is_always_set() -> io::Result<()> {
        let enforced = JobLimits {
            process_memory_bytes: 512 * 1024 * 1024,
            job_memory_bytes: 1024 * 1024 * 1024,
            max_processes: 3,
            cpu_percent: 37,
        };
        for limits in [
            JobLimits::default(),
            enforced,
            JobLimits {
                cpu_percent: u32::MAX,
                ..Default::default()
            },
        ] {
            let job = owned_job(limits)?;
            let mut actual = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            check(unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw mut actual).cast(),
                    size_of_val(&actual) as u32,
                    null_mut(),
                )
            })?;
            let info = actual.BasicLimitInformation;
            let cap_flags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_JOB_MEMORY;
            assert_ne!(info.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
            assert_eq!(
                info.LimitFlags & cap_flags,
                if limits == enforced { cap_flags } else { 0 }
            );
            assert_eq!(info.ActiveProcessLimit, limits.max_processes);
            assert_eq!(
                actual.ProcessMemoryLimit as u64,
                limits.process_memory_bytes
            );
            assert_eq!(actual.JobMemoryLimit as u64, limits.job_memory_bytes);
            let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
            check(unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectCpuRateControlInformation,
                    (&raw mut cpu).cast(),
                    size_of_val(&cpu) as u32,
                    null_mut(),
                )
            })?;
            if limits.cpu_percent == 0 {
                assert_eq!(cpu.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, 0);
            } else {
                assert_eq!(
                    cpu.ControlFlags,
                    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP
                );
                assert_eq!(
                    unsafe { cpu.Anonymous.CpuRate },
                    limits.cpu_percent.min(100) * 100
                );
            }
        }
        Ok(())
    }
}
