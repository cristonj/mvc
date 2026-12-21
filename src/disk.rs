//! Whole-file writes that a crash cannot leave half done.
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread::sleep,
    time::{Duration, UNIX_EPOCH},
};

/// Windows refuses access for a moment while another process replaces a file.
fn settle<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut wait = 1;
    loop {
        match action() {
            Err(e) if cfg!(windows) && wait <= 512 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                sleep(Duration::from_millis(wait));
                wait *= 2;
            }
            result => return result,
        }
    }
}

pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    // Do not retry a folder, which Windows also reports as access denied.
    settle(|| fs::read(path)).map_err(|e| if path.is_dir() { io::ErrorKind::IsADirectory.into() } else { e })
}

/// Read a file that may not exist.
pub fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Could not read {}", path.display())),
    }
}

/// Size and time of a file, to notice later changes without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    /// Nanoseconds since 1970.
    pub time: u64,
}
impl Stamp {
    pub fn of(data: &fs::Metadata) -> Self {
        let time = data.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        Self { size: data.len(), time: time.map_or(0, |t| t.as_nanos() as u64) }
    }
}

/// Write to a temporary file, flush it to the disk and rename it into place.
pub fn write(path: &Path, data: &[u8]) -> Result<Stamp> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temporary: PathBuf =
        parent.join(format!(".mvc-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let create = || File::options().write(true).create_new(true).open(&temporary);
    let mut file = match create() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(parent)?;
            create()
        }
        // Left by a crashed process that had the same number.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(&temporary)?;
            create()
        }
        result => result,
    }
    .with_context(|| format!("Could not write in {}", parent.display()))?;
    let result =
        file.write_all(data).and_then(|()| file.sync_all()).and_then(|()| file.metadata()).map(|data| Stamp::of(&data));
    drop(file);
    let result = result.and_then(|stamp| settle(|| fs::rename(&temporary, path)).map(|()| stamp));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("Could not write {}", path.display()))
}
