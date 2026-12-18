use super::{ensure, Context, Result, Value, FAILED};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use variant1_host::FileLock;
use variant1_kernel_supervisor::bridge::parse_payload;
use zeroize::Zeroizing;

const LIMIT: u64 = 4 * 1024 * 1024;

pub(super) struct Snapshot {
    _guard: FileLock,
    dir: PathBuf,
    pub tools: Value,
    pub digest: [u8; 32],
}

fn directory(dir: &Path) -> Result<()> {
    ensure!(
        dir.symlink_metadata()?.is_dir() && dir.canonicalize()? == dir,
        FAILED
    );
    Ok(())
}

fn regular(meta: &fs::Metadata) -> Result<()> {
    ensure!(meta.is_file() && meta.len() <= LIMIT, FAILED);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, FAILED);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, FAILED);
    }
    Ok(())
}

fn open(path: &Path, writing: bool) -> Result<File> {
    match path.symlink_metadata() {
        Ok(meta) => regular(&meta)?,
        Err(e) if e.kind() == ErrorKind::NotFound && writing => (),
        Err(e) => return Err(e.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(writing).create(writing);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    regular(&file.metadata()?)?;
    Ok(file)
}

fn read(dir: &Path) -> Result<Zeroizing<Vec<u8>>> {
    directory(dir)?;
    let mut data = Zeroizing::new(Vec::new());
    open(&dir.join("tools.json"), false)?
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, FAILED);
    Ok(data)
}

impl Snapshot {
    pub fn load(dir: &Path) -> Result<Self> {
        directory(dir)?;
        let guard = FileLock::acquire(open(&dir.join("tools.json.lock"), true)?)?;
        if guard.metadata()?.len() == 0 {
            (&*guard).write_all(b"0")?;
        }
        let data = read(dir)?;
        let tools = parse_payload(&data)?;
        ensure!(
            tools.is_object()
                && tools
                    .get("web_search")
                    .is_none_or(|v| v.is_null() || v.is_object()),
            FAILED
        );
        Ok(Self {
            _guard: guard,
            dir: dir.to_owned(),
            tools,
            digest: Sha256::digest(&data).into(),
        })
    }

    pub fn unchanged(&self) -> Result<()> {
        let digest: [u8; 32] = Sha256::digest(read(&self.dir)?.as_slice()).into();
        ensure!(digest == self.digest, FAILED);
        Ok(())
    }

    pub fn encode(&self) -> Result<(Zeroizing<Vec<u8>>, [u8; 32])> {
        let data = Zeroizing::new(serde_json::to_vec(&self.tools)?);
        ensure!(data.len() as u64 <= LIMIT, FAILED);
        let digest = Sha256::digest(&data).into();
        Ok((data, digest))
    }

    pub fn save(&self, data: &[u8]) -> Result<()> {
        ensure!(data.len() as u64 <= LIMIT, FAILED);
        let mut output = NamedTempFile::new_in(&self.dir)?;
        output.write_all(data)?;
        output.as_file().sync_all()?;
        self.unchanged()?;
        output
            .persist(self.dir.join("tools.json"))
            .context(FAILED)?;
        #[cfg(unix)]
        let _ = File::open(&self.dir).and_then(|dir| dir.sync_all());
        Ok(())
    }
}
