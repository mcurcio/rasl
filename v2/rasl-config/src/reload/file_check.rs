//! Slice 3a's feed, moved from `rasl-app/src/reload.rs`: look at each file's time and size
//! every [`INTERVAL`], load again once they have held still for one interval. Deleted in
//! 3e, when knobly's watch (which keeps this check for NFS shares) feeds the watch thread.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::load::{load_files, Load};
use crate::reload::task::WatchThread;

/// Time between looks at the files.
pub const INTERVAL: Duration = Duration::from_millis(500);

/// Each watched file's modification time and size, or `None` for one that is gone (or a
/// shipped file, which has no path on disk).
type Stamps = BTreeMap<PathBuf, Option<(SystemTime, u64)>>;

fn stamps(paths: &[PathBuf]) -> Stamps {
    paths
        .iter()
        .map(|p| {
            let stamp = std::fs::metadata(p)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            (p.clone(), stamp)
        })
        .collect()
}

/// Watch `paths` (the files the starting load read) for the config at `root`, handing each
/// new load to `watch`, until dropped. Runs on the caller's tokio runtime; file reads on
/// blocking threads.
///
/// After a load that read the files cleanly it watches what that load read; after one with
/// a problem (or an unreadable root) it watches what it watched and what that load read too
/// (a new include, broken or not), so fixing it reloads.
pub async fn file_check(root: PathBuf, paths: Vec<PathBuf>, watch: WatchThread) {
    let mut paths = paths;
    let mut seen = look(&paths).await;
    loop {
        tokio::time::sleep(INTERVAL).await;
        let mut now = look(&paths).await;
        if now == seen {
            continue;
        }
        // Let the writer finish: wait until nothing changes for one interval
        loop {
            tokio::time::sleep(INTERVAL).await;
            let again = look(&paths).await;
            if again == now {
                break;
            }
            now = again;
        }
        tracing::info!(path = %root.display(), "config_changed");
        let load = {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || load_files(&root)).await {
                Ok(load) => load,
                Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
                // The tokio runtime is shutting down
                Err(_) => return,
            }
        };
        if matches!(&load, Load::Loaded { tree: Ok(_), .. }) {
            paths = load.paths().to_vec();
        } else {
            for read in load.paths() {
                if !paths.contains(read) {
                    paths.push(read.clone());
                }
            }
        }
        // What the load read is as it was before it started (`now`), so a save that landed
        // while it ran is still seen as a change; it may have read new files
        seen = settled(look(&paths).await, &now);
        watch.hand_over(load);
    }
}

/// Each file's stamp, looked up off the runtime's worker threads (a hung network mount
/// stalls only a blocking thread).
async fn look(paths: &[PathBuf]) -> Stamps {
    let paths = paths.to_vec();
    tokio::task::spawn_blocking(move || stamps(&paths))
        .await
        .unwrap_or_default()
}

/// `fresh`, with every file `before` also stamped taking its stamp from `before`.
fn settled(mut fresh: Stamps, before: &Stamps) -> Stamps {
    for (p, stamp) in before {
        if let Some(slot) = fresh.get_mut(p) {
            *slot = *stamp;
        }
    }
    fresh
}
