use super::{BYTE_LIMIT, Clip};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::{class, msg_send, runtime::Bool};
use objc2_foundation::{NSBundle, NSString};
use std::{
    ffi::c_void,
    ptr,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

const UNAVAILABLE: &str =
    "Couldn’t record from the microphone. Check the input device and microphone access.";

fn permission() -> Result<(), &'static str> {
    if NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str("NSMicrophoneUsageDescription"))
        .and_then(|value| value.downcast::<NSString>().ok())
        .is_none_or(|value| value.is_empty())
    {
        return Err("Open the packaged desktop app to use the microphone.");
    }
    unsafe {
        let device = class!(AVCaptureDevice);
        let status: isize = msg_send![device,authorizationStatusForMediaType: AVMediaTypeAudio];
        match status {
            3 => Ok(()),
            0 => {
                let callback = RcBlock::new(|_: Bool| {});
                let _: () = msg_send![device, requestAccessForMediaType:AVMediaTypeAudio, completionHandler:&*callback];
                Err("After granting microphone access, choose Record again.")
            }
            _ => Err(
                "Microphone access is off. You can allow it in System Settings under Privacy & Security.",
            ),
        }
    }
}

#[repr(C)]
struct Format {
    rate: f64,
    id: u32,
    flags: u32,
    packet_bytes: u32,
    frames_per_packet: u32,
    frame_bytes: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut c_void,
    bytes: u32,
    user: *mut c_void,
    descriptions: u32,
    packets: *mut c_void,
    packet_count: u32,
}

type Queue = *mut c_void;
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewInputWithDispatchQueue(
        queue: *mut Queue,
        format: *const Format,
        flags: u32,
        dispatch: *const c_void,
        handler: *const c_void,
    ) -> i32;
    fn AudioQueueAllocateBuffer(queue: Queue, capacity: u32, out: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(
        queue: Queue,
        buffer: *mut Buffer,
        count: u32,
        descriptions: *const c_void,
    ) -> i32;
    fn AudioQueueStart(queue: Queue, when: *const c_void) -> i32;
    fn AudioQueueDispose(queue: Queue, immediate: u8) -> i32;
}

struct Samples {
    pcm: Zeroizing<Vec<u8>>,
    closed: bool,
    failed: bool,
}

pub(super) struct Capture {
    queue: Queue,
    samples: Arc<Mutex<Samples>>,
}

impl Capture {
    pub(super) fn start() -> Result<Self, &'static str> {
        objc2::MainThreadMarker::new().ok_or(UNAVAILABLE)?;
        permission()?;
        let format = Format {
            rate: super::RATE as f64,
            id: u32::from_be_bytes(*b"lpcm"),
            flags: (1 << 2) | (1 << 3),
            packet_bytes: 2,
            frames_per_packet: 1,
            frame_bytes: 2,
            channels: 1,
            bits: 16,
            reserved: 0,
        };
        let samples = Arc::new(Mutex::new(Samples {
            pcm: Zeroizing::new(Vec::with_capacity(BYTE_LIMIT)),
            closed: false,
            failed: false,
        }));
        let output = Arc::downgrade(&samples);
        let handler = RcBlock::new(
            move |queue: Queue,
                  raw: *mut c_void,
                  _time: *const c_void,
                  _count: u32,
                  _packets: *const c_void| {
                let raw = raw.cast::<Buffer>();
                let Some(out) = output.upgrade() else { return };
                let Ok(mut state) = out.try_lock() else {
                    return;
                };
                if state.closed || state.failed || state.pcm.len() >= BYTE_LIMIT {
                    return;
                }
                let Some(buffer) = (unsafe { raw.as_ref() }) else {
                    state.failed = true;
                    return;
                };
                if buffer.data.is_null()
                    || buffer.bytes > buffer.capacity
                    || !buffer.bytes.is_multiple_of(2)
                {
                    state.failed = true;
                    return;
                }
                let n = (buffer.bytes as usize).min(BYTE_LIMIT - state.pcm.len());
                let bytes = unsafe { std::slice::from_raw_parts(buffer.data.cast::<u8>(), n) };
                state.pcm.extend_from_slice(bytes);
                if state.pcm.len() < BYTE_LIMIT
                    && unsafe { AudioQueueEnqueueBuffer(queue, raw, 0, ptr::null()) } != 0
                {
                    state.failed = true;
                }
            },
        );
        let mut queue = ptr::null_mut();
        unsafe {
            let dispatch = ptr::from_ref(DispatchQueue::main()).cast();
            if AudioQueueNewInputWithDispatchQueue(
                &mut queue,
                &format,
                0,
                dispatch,
                RcBlock::as_ptr(&handler).cast(),
            ) != 0
                || queue.is_null()
            {
                return Err(UNAVAILABLE);
            }
            let live = Self { queue, samples };
            for _ in 0..3 {
                let mut buffer = ptr::null_mut();
                if AudioQueueAllocateBuffer(queue, 3200, &mut buffer) != 0
                    || buffer.is_null()
                    || AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null()) != 0
                {
                    return Err(UNAVAILABLE);
                }
            }
            if AudioQueueStart(queue, ptr::null()) != 0 {
                return Err(UNAVAILABLE);
            }
            Ok(live)
        }
    }

    pub(super) fn peaks(&self) -> Option<super::Peaks> {
        // Both this view and the input block run on the main queue. Never
        // wait for a buffer and never let audio bytes escape this guard.
        let state = self.samples.try_lock().ok()?;
        (!state.closed && !state.failed).then(|| super::recent_peaks(&state.pcm))
    }

    pub(super) fn complete(&self) -> bool {
        let Ok(state) = self.samples.lock() else {
            return true;
        };
        state.failed || state.pcm.len() >= BYTE_LIMIT
    }

    pub(super) fn finish(self) -> Option<Clip> {
        let mut state = self.samples.lock().ok()?;
        state.closed = true;
        if state.failed {
            return None;
        }
        Clip::from_pcm(std::mem::take(&mut state.pcm))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Ok(mut state) = self.samples.lock() {
            state.closed = true;
        }
        unsafe {
            AudioQueueDispose(self.queue, 1);
        }
    }
}
