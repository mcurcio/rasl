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
            let about = fs::metadata(&path)?;
            self.kept.push(Kept {
                size: about.len(),
                written: about.modified()?,
                path,
            });
        }
        // Names start with the time each was started
        self.kept.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(())
    }

    /// Make a new recording's file, named by `started`, making the folder if it is missing.
    ///
    /// # Errors
    /// If the disk refuses.
    pub(super) fn create(&self, started: SystemTime) -> io::Result<(PathBuf, File)> {
        match fs::create_dir(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let name = DateTime::<Utc>::from(started).format("%Y%m%dT%H%M%S%.3fZ");
        let path = self.path.join(format!("{name}.{EXTENSION}"));
        let file = File::create_new(&path)?;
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
    /// written are within the size limit, and every one past its age at `now`. Returns whether
    /// that left the size within the limit: it does not when the open one alone is over.
    ///
    /// # Errors
    /// If one cannot be deleted. It stays listed, to be tried again.
    pub(super) fn trim(&mut self, open: u64, now: SystemTime) -> io::Result<bool> {
        let mut total = open + self.kept.iter().map(|k| k.size).sum::<u64>();
        while let Some(oldest) = self.kept.first() {
            let expired = self.expiry(oldest).is_some_and(|at| at <= now);
            if total <= self.max_size && !expired {
                break;
            }
            match fs::remove_file(&oldest.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            tracing::debug!(path = %oldest.path.display(), expired, "recording_deleted");
            total -= oldest.size;
            self.kept.remove(0);
        }
        Ok(total <= self.max_size)
    }

    fn expiry(&self, kept: &Kept) -> Option<SystemTime> {
        kept.written.checked_add(self.keep?)
    }

    /// When the oldest finished recording passes its age, if recordings have one.
    pub(super) fn next_expiry(&self) -> Option<SystemTime> {
        self.expiry(self.kept.first()?)
    }
}
