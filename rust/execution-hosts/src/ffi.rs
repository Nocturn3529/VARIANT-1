use crate::bounded::{run_bounded, Limits};
use crate::{invalid, Process, SpawnSpec, Stream};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

const PENDING: i32 = 1;
const ERROR: i32 = 2;
const PANIC: i32 = 3;

#[repr(C)]
struct Reply {
    handle: u64,
    value: i64,
    os_error: i32,
    message: [u8; 512],
}

struct Registry {
    next: u64,
    entries: HashMap<u64, Arc<Process>>,
}

static PROCESSES: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        next: 1,
        entries: HashMap::new(),
    })
});

fn process(id: u64) -> io::Result<Arc<Process>> {
    PROCESSES
        .lock()
        .map_err(|_| io::Error::other("process registry failed"))?
        .entries
        .get(&id)
        .cloned()
        .ok_or_else(|| invalid("unknown or retired execution handle"))
}

unsafe fn bytes<'a>(data: *const u8, len: usize) -> io::Result<&'a [u8]> {
    if len == 0 {
        return Ok(&[]);
    }
    if data.is_null() || len > isize::MAX as usize {
        return Err(invalid("invalid input buffer"));
    }
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

unsafe fn guard(reply: *mut Reply, operation: impl FnOnce(&mut Reply) -> io::Result<i64>) -> i32 {
    let Some(out) = (unsafe { reply.as_mut() }) else {
        return ERROR;
    };
    match catch_unwind(AssertUnwindSafe(|| operation(out))) {
        Ok(Ok(value)) => {
            out.value = value;
            0
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => PENDING,
        Ok(Err(e)) => {
            out.os_error = e.raw_os_error().unwrap_or(0);
            let message = e.to_string();
            let n = message.len().min(out.message.len() - 1);
            out.message[..n].copy_from_slice(&message.as_bytes()[..n]);
            out.message[n] = 0;
            ERROR
        }
        Err(_) => PANIC,
    }
}

#[no_mangle]
extern "C" fn variant1_execution_abi() -> u32 {
    1
}

#[no_mangle]
extern "C" fn variant1_execution_pty_available() -> u8 {
    catch_unwind(Process::pty_available).unwrap_or(false).into()
}

#[no_mangle]
unsafe extern "C" fn variant1_execution_spawn(
    data: *const u8,
    len: usize,
    reply: *mut Reply,
) -> i32 {
    let launch = |out: &mut Reply| {
        let spec = serde_json::from_slice(unsafe { bytes(data, len)? })?;
        let child = Arc::new(Process::spawn(spec)?);
        let pid = child.pid();
        let mut table = PROCESSES
            .lock()
            .map_err(|_| io::Error::other("process registry failed"))?;
        let id = table.next;
        table.next = id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("execution handles exhausted"))?;
        table.entries.insert(id, child);
        out.handle = id;
        Ok(i64::from(pid))
    };
    unsafe { guard(reply, launch) }
}

#[no_mangle]
unsafe extern "C" fn variant1_execution_read(
    id: u64,
    stream: u8,
    buf: *mut u8,
    capacity: usize,
    reply: *mut Reply,
) -> i32 {
    let read = |_: &mut Reply| {
        if buf.is_null() || capacity == 0 || capacity > isize::MAX as usize {
            return Err(invalid("invalid output buffer"));
        }
        let stream = match stream {
            1 => Stream::Stdout,
            2 => Stream::Stderr,
            3 => Stream::Terminal,
            _ => return Err(invalid("unknown output stream")),
        };
        let target = unsafe { slice::from_raw_parts_mut(buf, capacity) };
        Ok(process(id)?.read(stream, target)? as i64)
    };
    unsafe { guard(reply, read) }
}

#[no_mangle]
unsafe extern "C" fn variant1_execution_write(
    id: u64,
    data: *const u8,
    len: usize,
    reply: *mut Reply,
) -> i32 {
    let write = |_: &mut Reply| Ok(process(id)?.write(unsafe { bytes(data, len)? })? as i64);
    unsafe { guard(reply, write) }
}

#[no_mangle]
unsafe extern "C" fn variant1_execution_control(
    id: u64,
    op: u8,
    a: u16,
    b: u16,
    reply: *mut Reply,
) -> i32 {
    let control = |_: &mut Reply| {
        let child = process(id)?;
        match op {
            1 => child
                .try_wait()?
                .ok_or_else(|| io::ErrorKind::WouldBlock.into()),
            2 => child.active_process_count().map(i64::from),
            3 => child.close_input().map(|()| 0),
            4 => child.resize(a, b).map(i64::from),
            5 => child.interrupt().map(i64::from),
            6 => child.terminate(a != 0).map(|()| 0),
            7 => {
                if a != 0 {
                    child.terminate(true)?;
                } else if child.active_process_count()? != 0 {
                    return Err(invalid(
                        "cannot release a live owned process tree without termination",
                    ));
                }
                let code = child
                    .try_wait()?
                    .ok_or_else(|| io::Error::other("child exit pending"))?;
                PROCESSES
                    .lock()
                    .map_err(|_| io::Error::other("process registry failed"))?
                    .entries
                    .remove(&id);
                Ok(code)
            }
            _ => Err(invalid("unknown execution operation")),
        }
    };
    unsafe { guard(reply, control) }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundedSpec {
    spec: SpawnSpec,
    timeout_ms: u64,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    terminate_on_overflow: bool,
}

type Cancel = extern "C" fn() -> u8;
type Collect = extern "C" fn(*const u8, usize, *const u8, usize, u8) -> u8;

#[no_mangle]
unsafe extern "C" fn variant1_execution_run(
    data: *const u8,
    len: usize,
    input: *const u8,
    input_len: usize,
    cancelled: Option<Cancel>,
    collect: Option<Collect>,
    reply: *mut Reply,
) -> i32 {
    let execute = |_: &mut Reply| {
        let request: BoundedSpec = serde_json::from_slice(unsafe { bytes(data, len)? })?;
        let collect = collect.ok_or_else(|| invalid("missing bounded output collector"))?;
        let limits = Limits {
            timeout: Duration::from_millis(request.timeout_ms),
            max_stdout_bytes: request.max_stdout_bytes,
            max_stderr_bytes: request.max_stderr_bytes,
            terminate_on_overflow: request.terminate_on_overflow,
        };
        let result = run_bounded(
            request.spec,
            unsafe { bytes(input, input_len)? },
            &limits,
            || cancelled.is_some_and(|callback| callback() != 0),
        )?;
        let flags = u8::from(result.timed_out)
            | (u8::from(result.cancelled) << 1)
            | (u8::from(result.stdout_limit_exceeded) << 2)
            | (u8::from(result.stderr_limit_exceeded) << 3);
        if collect(
            result.stdout.as_ptr(),
            result.stdout.len(),
            result.stderr.as_ptr(),
            result.stderr.len(),
            flags,
        ) == 0
        {
            return Err(io::Error::other("bounded output collection failed"));
        }
        Ok(result.returncode)
    };
    unsafe { guard(reply, execute) }
}
