//! Where the transcript page cache is kept between runs of the client.
//!
//! Native builds write one file in the per-user state directory, readable by
//! the owner only; the browser build writes one `localStorage` entry. A missing,
//! unreadable, or malformed store is the same as an empty one: the cache is an
//! optimisation, so a failure is logged and never reaches the person.

use super::transcript_cache::{MAX_STORED_BYTES, StoredCache};
use super::*;

/// How often a changed cache is written out. A burst of page reads becomes one
/// write, and a crash loses at most this much of what was read.
const SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

impl LoomView {
    /// Writes the transcript cache to this device's storage whenever it has
    /// changed, for as long as the view lives.
    pub(crate) fn watch_transcript_cache(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(SAVE_INTERVAL).await;
                let Ok(stored) = view.update(cx, |view, _| view.stored_transcript_cache()) else {
                    return;
                };
                let Some(stored) = stored else {
                    continue;
                };
                #[cfg(not(target_family = "wasm"))]
                cx.background_spawn(async move { save(&stored) }).await;
                #[cfg(target_family = "wasm")]
                save(&stored);
            }
        })
        .detach();
    }

    /// The cache to write now, or `None` when storage is already current.
    pub(crate) fn stored_transcript_cache(&mut self) -> Option<StoredCache> {
        self.transcript_cache.take_dirty().then(|| {
            self.transcript_cache
                .to_stored(Timestamp::now().as_unix_millis(), MAX_STORED_BYTES)
        })
    }

    /// Forgets every cached page, in memory and on this device.
    pub(crate) fn clear_transcript_cache(&mut self, cx: &mut Context<Self>) {
        self.transcript_cache.clear();
        // Cleared now rather than at the next write, so a restart straight
        // after cannot bring it back.
        let _ = self.transcript_cache.take_dirty();
        clear();
        cx.notify();
    }
}

/// Reads the stored cache, if there is one.
#[cfg(not(test))]
pub(super) fn load() -> Option<StoredCache> {
    backend::load()
}

/// Replaces the stored cache.
pub(super) fn save(stored: &StoredCache) {
    #[cfg(not(test))]
    backend::save(stored);
    #[cfg(test)]
    let _ = stored;
}

/// Removes the stored cache.
pub(super) fn clear() {
    #[cfg(not(test))]
    backend::clear();
}

#[cfg(not(target_family = "wasm"))]
mod backend {
    use std::{
        fs,
        io::Write as _,
        path::{Path, PathBuf},
    };

    use super::StoredCache;

    #[cfg(not(test))]
    const FILE_NAME: &str = "transcript-cache.json";

    #[cfg(not(test))]
    fn path() -> PathBuf {
        loom_core::state_dir().join(FILE_NAME)
    }

    #[cfg(not(test))]
    pub(super) fn load() -> Option<StoredCache> {
        load_from(&path())
    }

    #[cfg(not(test))]
    pub(super) fn save(stored: &StoredCache) {
        let path = path();
        if let Err(error) = save_to(&path, stored) {
            log::warn!(
                "could not save the transcript cache '{}': {error}",
                path.display()
            );
        }
    }

    #[cfg(not(test))]
    pub(super) fn clear() {
        clear_at(&path());
    }

    pub(super) fn load_from(path: &Path) -> Option<StoredCache> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                log::warn!(
                    "could not read the transcript cache '{}': {error}",
                    path.display()
                );
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(stored) => Some(stored),
            Err(error) => {
                log::warn!(
                    "ignoring the transcript cache '{}': {error}",
                    path.display()
                );
                None
            }
        }
    }

    pub(super) fn save_to(path: &Path, stored: &StoredCache) -> std::io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("the cache path has no parent"))?;
        loom_core::create_private_dir(parent)?;
        let bytes = serde_json::to_vec(stored).map_err(std::io::Error::other)?;
        let temporary: PathBuf = path.with_extension("json.tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            // A conversation is private to the person who had it.
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    }

    pub(super) fn clear_at(path: &Path) {
        if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "could not remove the transcript cache '{}': {error}",
                path.display()
            );
        }
    }
}

#[cfg(all(target_family = "wasm", not(test)))]
mod backend {
    use super::StoredCache;
    use crate::browser::{browser_storage, describe_js};

    const STORAGE_KEY: &str = "loom.transcript_cache";

    pub(super) fn load() -> Option<StoredCache> {
        let storage = browser_storage().ok()?;
        let serialized = storage.get_item(STORAGE_KEY).ok().flatten()?;
        match serde_json::from_str(&serialized) {
            Ok(stored) => Some(stored),
            Err(error) => {
                log::warn!("ignoring the stored transcript cache: {error}");
                None
            }
        }
    }

    pub(super) fn save(stored: &StoredCache) {
        let Ok(storage) = browser_storage() else {
            return;
        };
        let Ok(serialized) = serde_json::to_string(stored) else {
            return;
        };
        // A full quota is not an error worth showing: the cache simply stays
        // as it was, and the next write may fit.
        if let Err(error) = storage.set_item(STORAGE_KEY, &serialized) {
            log::warn!(
                "could not store the transcript cache: {}",
                describe_js(&error)
            );
        }
    }

    pub(super) fn clear() {
        if let Ok(storage) = browser_storage() {
            let _ = storage.remove_item(STORAGE_KEY);
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::backend::{clear_at, load_from, save_to};
    use super::*;
    use crate::view::transcript_cache::TranscriptPageCache;

    fn temporary_path() -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!("loom-transcript-cache-{}", uuid::Uuid::new_v4()))
            .join("transcript-cache.json")
    }

    #[test]
    fn a_missing_or_malformed_file_is_an_empty_cache() {
        let path = temporary_path();
        assert!(load_from(&path).is_none());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not json").unwrap();
        assert!(load_from(&path).is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_cache_round_trips_through_a_private_file_and_clears() {
        let path = temporary_path();
        let stored = TranscriptPageCache::default().to_stored(0, MAX_STORED_BYTES);
        save_to(&path, &stored).unwrap();
        assert!(load_from(&path).is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o077,
                0,
                "only the owner may read the cache: {mode:o}"
            );
        }
        clear_at(&path);
        assert!(load_from(&path).is_none());
        // Clearing what is not there is not an error.
        clear_at(&path);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
