use std::panic::{catch_unwind, AssertUnwindSafe};
use std::{ptr, slice, str};
use variant1_kernel_supervisor::bridge::{parse_payload, Bridge, BridgeError, ResponseFrames};

#[repr(C)]
struct Config {
    secret: *const u8,
    secret_len: usize,
    nonce: *const u8,
    nonce_len: usize,
    generation: u64,
    limit: usize,
}

struct Cursor {
    current: Vec<u8>,
    remaining: Option<ResponseFrames>,
}

#[repr(C)]
#[derive(Default)]
struct Output {
    data: *const u8,
    len: usize,
    owner: *mut Cursor,
}

impl Output {
    fn set(&mut self, bytes: &[u8]) {
        self.data = bytes.as_ptr();
        self.len = bytes.len();
    }
}

fn guard(operation: impl FnOnce() -> Result<(), BridgeError>) -> i32 {
    match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(())) => 0,
        Ok(Err(BridgeError::Configuration)) => 1,
        Ok(Err(BridgeError::Length)) => 2,
        Ok(Err(BridgeError::Authentication)) => 3,
        Ok(Err(BridgeError::Schema)) => 4,
        Ok(Err(BridgeError::Generation)) => 5,
        Ok(Err(BridgeError::Object)) => 6,
        Ok(Err(BridgeError::Request)) => 7,
        Ok(Err(_)) => 8,
        Err(_) => 9,
    }
}

unsafe fn bytes<'a>(data: *const u8, len: usize) -> Result<&'a [u8], BridgeError> {
    if data.is_null() || len > isize::MAX as usize {
        return Err(BridgeError::Configuration);
    }
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

unsafe fn open(
    config: *const Config,
    data: *const u8,
    len: usize,
    output: *mut Output,
    prepare: impl FnOnce(Bridge<'_>, &[u8]) -> Result<Cursor, BridgeError>,
) -> i32 {
    guard(|| {
        let config = unsafe { config.as_ref() }.ok_or(BridgeError::Configuration)?;
        let output = unsafe { output.as_mut() }.ok_or(BridgeError::Configuration)?;
        if !output.owner.is_null() {
            return Err(BridgeError::Configuration);
        }
        let secret = unsafe { bytes(config.secret, config.secret_len)? };
        let nonce = unsafe { bytes(config.nonce, config.nonce_len)? };
        let bridge = Bridge::new(
            secret,
            str::from_utf8(nonce).map_err(|_| BridgeError::Configuration)?,
            config.generation,
            config.limit,
        )?;
        let cursor = Box::new(prepare(bridge, unsafe { bytes(data, len)? })?);
        output.set(&cursor.current);
        output.owner = Box::into_raw(cursor);
        Ok(())
    })
}

#[no_mangle]
unsafe extern "C" fn variant1_bridge_verify(
    config: *const Config,
    data: *const u8,
    len: usize,
    output: *mut Output,
) -> i32 {
    let verify = |bridge: Bridge<'_>, body: &[u8]| {
        let verified = bridge.authenticate(body)?;
        Ok(Cursor {
            current: serde_json::to_vec(&verified)?,
            remaining: None,
        })
    };
    unsafe { open(config, data, len, output, verify) }
}

#[no_mangle]
unsafe extern "C" fn variant1_bridge_response(
    config: *const Config,
    data: *const u8,
    len: usize,
    output: *mut Output,
) -> i32 {
    let response = |bridge: Bridge<'_>, body: &[u8]| {
        let mut frames = bridge.response(parse_payload(body)?)?;
        Ok(Cursor {
            current: frames.next().ok_or(BridgeError::Length)??,
            remaining: Some(frames),
        })
    };
    unsafe { open(config, data, len, output, response) }
}

#[no_mangle]
unsafe extern "C" fn variant1_bridge_next(output: *mut Output) -> i32 {
    guard(|| {
        let output = unsafe { output.as_mut() }.ok_or(BridgeError::Configuration)?;
        let cursor = unsafe { output.owner.as_mut() }.ok_or(BridgeError::Configuration)?;
        output.len = 0;
        output.data = ptr::null();
        if let Some(frame) = cursor.remaining.as_mut().and_then(Iterator::next) {
            cursor.current = frame?;
            output.set(&cursor.current);
        }
        Ok(())
    })
}

#[no_mangle]
unsafe extern "C" fn variant1_bridge_free(output: *mut Output) {
    guard(|| {
        if let Some(output) = unsafe { output.as_mut() } {
            let previous = std::mem::take(output);
            if !previous.owner.is_null() {
                drop(unsafe { Box::from_raw(previous.owner) });
            }
        }
        Ok(())
    });
}
