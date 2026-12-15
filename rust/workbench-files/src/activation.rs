mod slot;

use slot::Slot;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const WINDOW_LOCK: &str = "desktop.window.lock";
const CLIENT: &str = "desktop.client.lock";
const ACK: &str = "desktop.ack.lock";
const TIMEOUT: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_millis(15);

const MODES: [Mode; 4] = [Mode::Native, Mode::Trial, Mode::Python, Mode::Adapter];

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Native,
    Trial,
    Python,
    Adapter,
}

impl Mode {
    fn files(self) -> [&'static str; 2] {
        match self {
            Self::Native => ["desktop.native.ready.lock", "desktop.native.focus.lock"],
            Self::Trial => ["desktop.trial.ready.lock", "desktop.trial.focus.lock"],
            Self::Python => ["desktop.python.ready.lock", "desktop.python.focus.lock"],
            Self::Adapter => ["desktop.adapter.ready.lock", "desktop.adapter.focus.lock"],
        }
    }
}

pub fn files() -> impl Iterator<Item = &'static str> {
    [WINDOW_LOCK, CLIENT, ACK]
        .into_iter()
        .chain(MODES.into_iter().flat_map(Mode::files))
}

pub enum Entry {
    Primary(Owner),
    Forwarded,
}

struct Channel {
    root: PathBuf,
    owner: Slot,
    client: Slot,
    ready: Slot,
    request: Slot,
    ack: Slot,
}

pub struct Owner {
    channel: Box<Channel>,
    delivered: Mutex<bool>,
}

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "Another window owns this profile",
    )
}

fn wait(
    start: Instant,
    limit: Duration,
    mut check: impl FnMut() -> io::Result<bool>,
) -> io::Result<()> {
    while start.elapsed() < limit {
        if check()? {
            return Ok(());
        }
        std::thread::sleep(RETRY);
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "The existing window did not respond",
    ))
}

fn directory(root: &Path) -> io::Result<()> {
    let info = root.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err(changed());
        }
    }
    if root.is_absolute() && info.is_dir() {
        Ok(())
    } else {
        Err(changed())
    }
}

pub fn acquire(profile: &Path, mode: Mode) -> io::Result<Entry> {
    enter(profile, mode, TIMEOUT)
}

fn enter(root: &Path, mode: Mode, limit: Duration) -> io::Result<Entry> {
    directory(root)?;
    let start = Instant::now();
    let client = Slot::open(root, CLIENT, true)?;
    wait(start, limit, || client.claim())?;
    let owner = Slot::open(root, WINDOW_LOCK, true)?;
    let primary = owner.claim()?;
    let ack = Slot::open(root, ACK, primary)?;
    if !primary {
        wait(start, limit, || ack.claim())?;
        for alternative in MODES.into_iter().filter(|m| *m != mode) {
            let other = match Slot::open(root, alternative.files()[0], false) {
                Ok(other) => other,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if other.busy()? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "This profile is open in another mode",
                ));
            }
        }
    }
    let [ready, request] = mode.files();
    let channel = Channel {
        root: root.to_owned(),
        owner,
        client,
        ready: Slot::open(root, ready, primary)?,
        request: Slot::open(root, request, primary)?,
        ack,
    };
    channel.check()?;
    if primary {
        if !channel.ready.claim()? || channel.request.busy()? || channel.ack.busy()? {
            return Err(changed());
        }
        channel.client.release()?;
        return Ok(Entry::Primary(Owner {
            channel: Box::new(channel),
            delivered: Mutex::new(false),
        }));
    }
    channel.forward(start, limit)?;
    Ok(Entry::Forwarded)
}

impl Channel {
    fn check(&self) -> io::Result<()> {
        directory(&self.root)?;
        for file in [
            &self.owner,
            &self.client,
            &self.ready,
            &self.request,
            &self.ack,
        ] {
            file.check(&self.root)?;
        }
        Ok(())
    }

    fn forward(&self, start: Instant, limit: Duration) -> io::Result<()> {
        if !self.owner.busy()? || !self.ready.busy()? {
            return Err(changed());
        }
        wait(start, limit, || self.request.claim())?;
        self.ack.release()?;
        wait(start, limit, || self.ready.claim())?;
        self.check()?;
        if !self.ack.busy()? || !self.owner.busy()? {
            return Err(changed());
        }
        self.ready.release()?;
        self.request.release()
    }
}

impl Owner {
    pub fn poll(&self, on_focus: impl FnOnce()) -> io::Result<bool> {
        let mut delivered = self.delivered.try_lock().map_err(|_| changed())?;
        let c = &self.channel;
        if !c.request.busy()? {
            if *delivered && c.ready.claim()? {
                c.ack.release()?;
                *delivered = false;
            }
            return Ok(false);
        }
        if *delivered || !c.client.busy()? || !c.ack.claim()? {
            return Ok(false);
        }
        if !c.request.busy()? || !c.client.busy()? {
            c.ack.release()?;
            return Ok(false);
        }
        c.check()?;
        on_focus();
        *delivered = true;
        c.ready.release()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
