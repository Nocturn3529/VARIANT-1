use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

const LIMIT: usize = 32 << 20;

pub(crate) fn decode_reply(msg: &Value) -> Option<Vec<u8>> {
    bounded(msg, 11 << 20)
}

pub(super) fn decode(msg: &Value) -> Option<Vec<u8>> {
    bounded(msg, LIMIT)
}

pub(crate) fn decode_sample(msg: &Value) -> Option<Vec<u8>> {
    bounded(msg, 4 << 20)
}

fn bounded(msg: &Value, limit: usize) -> Option<Vec<u8>> {
    let raw = msg["audio"].as_str()?;
    if raw.len() > limit.div_ceil(3) * 4 {
        return None;
    }
    let audio = STANDARD.decode(raw).ok()?;
    if audio.len() > limit {
        return None;
    }
    match msg["mime_type"].as_str()? {
        "audio/wav" if audio.starts_with(b"RIFF") && audio.get(8..12) == Some(b"WAVE") => {
            Some(audio)
        }
        "audio/mpeg"
            if audio.starts_with(b"ID3")
                || matches!(audio.as_slice(),[255,b,..] if b & 0xe0 == 0xe0) =>
        {
            Some(audio)
        }
        _ => None,
    }
}

#[cfg(not(any(test, feature = "smoke")))]
mod output {
    use objc2::{AnyThread, rc::Retained};
    use objc2_app_kit::NSSound;
    use objc2_foundation::NSData;
    pub(crate) struct Sound(Retained<NSSound>);
    impl Sound {
        pub fn start(bytes: Vec<u8>) -> Option<Self> {
            let data = NSData::from_vec(bytes);
            let sound = NSSound::initWithData(NSSound::alloc(), &data)?;
            sound.play().then_some(Self(sound))
        }
        pub fn is_playing(&self) -> bool {
            self.0.isPlaying()
        }
    }
    impl Drop for Sound {
        fn drop(&mut self) {
            self.0.stop();
        }
    }
}

#[cfg(any(test, feature = "smoke"))]
mod output {
    pub(crate) struct Sound;
    impl Sound {
        pub fn start(_: Vec<u8>) -> Option<Self> {
            Some(Self)
        }
        pub fn is_playing(&self) -> bool {
            true
        }
    }
}

pub(crate) use output::Sound;
