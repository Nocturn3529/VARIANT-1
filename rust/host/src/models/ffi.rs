use super::{ChatEvent, ChatStream, Diagnostics, Disposition, StreamError};
use serde::Serialize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

struct Handle {
    stream: ChatStream,
    output: Vec<u8>,
}

#[derive(Serialize)]
struct Response<'a> {
    events: Vec<ChatEvent>,
    diagnostics: &'a Diagnostics,
    disposition: Option<Disposition>,
    error: Option<StreamError>,
}

#[no_mangle]
pub extern "C" fn variant1_model_stream_abi() -> u32 {
    1
}

#[no_mangle]
pub extern "C" fn variant1_model_stream_new(max_chars: usize) -> *mut std::ffi::c_void {
    Box::into_raw(Box::new(Handle {
        stream: ChatStream::new(max_chars),
        output: Vec::new(),
    }))
    .cast()
}

#[no_mangle]
pub unsafe extern "C" fn variant1_model_stream_feed(
    handle: *mut std::ffi::c_void,
    data: *const u8,
    len: usize,
    end: bool,
    output_len: *mut usize,
) -> *const u8 {
    if handle.is_null()
        || output_len.is_null()
        || data.is_null()
        || len > 64 * 1024
        || (end && len != 0)
    {
        return ptr::null();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let handle = &mut *handle.cast::<Handle>();
        let mut events = Vec::new();
        let result = if end {
            handle
                .stream
                .finish(|event| events.push(event))
                .map(|turn| Some(turn.disposition))
        } else {
            let bytes = std::slice::from_raw_parts(data, len);
            handle
                .stream
                .feed(bytes, |event| events.push(event))
                .map(|()| None)
        };
        let message = Response {
            events,
            diagnostics: handle.stream.diagnostics(),
            disposition: result.ok().flatten(),
            error: result.err(),
        };
        handle.output.clear();
        if serde_json::to_writer(&mut handle.output, &message).is_err() {
            return ptr::null();
        }
        *output_len = handle.output.len();
        handle.output.as_ptr()
    }))
    .unwrap_or(ptr::null())
}

#[no_mangle]
pub unsafe extern "C" fn variant1_model_stream_free(handle: *mut std::ffi::c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle.cast::<Handle>()));
    }
}
