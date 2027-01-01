//! Where recordings are kept: one folder per `Recorder`, held to its limits by deleting whole
//! files, oldest first.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

/// The environment variable naming the folder every recording goes under. Unset or empty:
/// nothing is recorded.
pub const RECORDINGS_DIR: &str = "RASL_RECORDINGS_DIR";

/// The file name extension of a recording.
const EXTENSION: &str = "mcap";

/// The folder [`RECORDINGS_DIR`] names, or `None` when it is unset or empty.
pub fn recordings_dir() -> Option<PathBuf> {
    std::env::var_os(RECORDINGS_DIR)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// A finished recording.
#[derive(Debug, Clone)]
struct Kept {
    path: PathBuf,
    size: u64,
    /// When it was last written.
    written: SystemTime,
}

/// One recorder's folder and its limits.
#[derive(Debug)]
pub(super) struct Folder {
    /// The folder every recorder's folder is in. It must exist: a missing one is a disk that is
    /// not mounted, and making it would fill the disk it should have been mounted over.
    root: PathBuf,
    path: PathBuf,
    max_size: u64,
    keep: Option<Duration>,
    /// The finished recordings, oldest first.
    kept: Vec<Kept>,
}

impl Folder {
    /// The folder for the recorder `node_id` under `root`, not yet looked at. A nested
    /// graph's node (`left/rec`) gets one level too (`left.rec`; no id has a dot).
    pub(super) fn new(root: &Path, node_id: &str, max_size: u64, keep: Option<Duration>) -> Self {
        Self {
            path: root.join(node_id.replace('/', ".")),
            root: root.to_path_buf(),
            max_size,
            keep,
            kept: Vec::new(),
        }
    }

    /// List the finished recordings. Nothing when the folder does not exist yet. Files that are
    /// not recordings are left alone, and not counted.
    ///
    /// # Errors
    /// If the root is missing or the folder cannot be read.
    pub(super) fn scan(&mut self) -> io::Result<()> {
        self.kept.clear();
        fs::metadata(&self.root)?;
        let entries = match fs::read_dir(&self.path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != EXTENSION) {
                continue;
            }
            // One that cannot be looked at does not keep the others from being held to the limits
            let Ok(about) = fs::symlink_metadata(&path) else {
                continue;
            };
            if about.is_file() {
                self.kept.push(Kept {
                    size: about.len(),
                    written: about.modified()?,
                    path,
                });
            }
        }
        // Names start with the time each was started
        self.kept.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(())
    }

    /// Make a new recording's file, named by `started` (or the next
    /// millisecond no other is named by), making the folder if it is missing.
    ///
    /// # Errors
    /// If the disk refuses.
    pub(super) fn create(&self, started: SystemTime) -> io::Result<(PathBuf, File)> {
        match fs::create_dir(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let mut named = DateTime::<Utc>::from(started);
        let (path, file) = loop {
            let name = named.format("%Y%m%dT%H%M%S%.3fZ");
            let path = self.path.join(format!("{name}.{EXTENSION}"));
            match File::create_new(&path) {
                Ok(file) => break (path, file),
                // One started in the same millisecond, or the clock was set back
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    named += chrono::TimeDelta::milliseconds(1);
                }
                Err(e) => return Err(e),
            }
        };
        // So that a power cut does not lose the file's name, where folders can be synced
        #[cfg(unix)]
        let _ = File::open(&self.path).and_then(|folder| folder.sync_all());
        Ok((path, file))
    }

    /// Count the recording at `path`, now finished.
    pub(super) fn add(&mut self, path: PathBuf) {
        if let Ok(about) = fs::metadata(&path) {
            self.kept.push(Kept {
                size: about.len(),
                written: about.modified().unwrap_or_else(|_| SystemTime::now()),
                path,
            });
        }
    }

    /// Delete the oldest finished recordings until they and the `open` bytes of the one being
    /// written are within the size limit, and every one past its age at `now`.
    ///
    /// # Errors
    /// The first failure to delete one. It stays listed, to be tried again; the others are
    /// deleted all the same.
    pub(super) fn trim(&mut self, open: u64, now: SystemTime) -> io::Result<()> {
        let mut total = open + self.kept.iter().map(|k| k.size).sum::<u64>();
        let mut failed = Ok(());
        for kept in std::mem::take(&mut self.kept) {
            let expired = self.expiry(&kept).is_some_and(|at| at <= now);
            if total <= self.max_size && !expired {
                self.kept.push(kept);
                continue;
            }
            match fs::remove_file(&kept.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    failed = failed.and(Err(e));
                    self.kept.push(kept);
                }
                _ => {
                    tracing::debug!(path = %kept.path.display(), expired, "recording_deleted");
                    total -= kept.size;
                }
            }
        }
        failed
    }

    fn expiry(&self, kept: &Kept) -> Option<SystemTime> {
        kept.written.checked_add(self.keep?)
    }

    /// When the next finished recording passes its age, if recordings have one.
    pub(super) fn next_expiry(&self) -> Option<SystemTime> {
        self.kept.iter().filter_map(|k| self.expiry(k)).min()
    }

    /// How large one file may get before the next is started: an eighth of the limit, so that
    /// what is kept is at least three quarters of it (an eighth is kept free, too), unless the
    /// disk stalled and one file took more.
    pub(super) fn file_size(&self) -> u64 {
        self.max_size / 8
    }
}
