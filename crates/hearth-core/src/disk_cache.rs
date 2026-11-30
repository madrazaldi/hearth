//! A small on-disk cache for what the previewer fetched, so a restart does
//! not fetch every avatar and link preview again.
//!
//! One file per entry, named by a hash of its key. Entries expire, and the
//! directory is kept under a byte budget by deleting the oldest files. What
//! comes back is only as trustworthy as the directory: the caller checks it.

use crate::irc::time::now_ms;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Everything in the directory together.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// A larger entry is not kept; it is fetched again next time.
const MAX_ENTRY: u64 = 2 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    max_entry: u64,
    ttl: Duration,
    /// Bytes on disk as far as we know; `None` until the first sweep has counted them.
    total: Mutex<Option<u64>>,
}

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    key: String,
    /// When it was fetched, ms.
    at: i64,
    value: T,
}

impl DiskCache {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_limits(dir, MAX_BYTES, MAX_ENTRY, TTL)
    }

    fn with_limits(dir: PathBuf, max_bytes: u64, max_entry: u64, ttl: Duration) -> Self {
        DiskCache { dir, max_bytes, max_entry, ttl, total: Mutex::new(None) }
    }

    fn path(&self, key: &str) -> PathBuf {
        let hash = Sha256::digest(key.as_bytes());
        let name: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!("{name}.json"))
    }

    /// The entry stored under `key`, unless it is missing, expired or unreadable.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let path = self.path(key);
        let bytes = std::fs::read(&path).ok()?;
        let entry = serde_json::from_slice::<Entry<T>>(&bytes).ok().filter(|e| {
            let age = now_ms() - e.at;
            e.key == key && age >= 0 && age < self.ttl.as_millis() as i64
        });
        if entry.is_none() {
            let _ = std::fs::remove_file(&path);
        }
        entry.map(|e| e.value)
    }

    /// Store `value` under `key`. Failures are only logged: the cache is a convenience.
    pub fn put<T: Serialize>(&self, key: &str, value: &T) {
        let Ok(bytes) = serde_json::to_vec(&Entry { key: key.to_string(), at: now_ms(), value }) else { return };
        let len = bytes.len() as u64;
        if len > self.max_entry {
            return;
        }
        if let Err(e) = self.write(&self.path(key), &bytes) {
            log::debug!("could not cache to {}: {e}", self.dir.display());
            return;
        }
        let mut total = self.total.lock().unwrap();
        match total.as_mut() {
            Some(t) if *t + len <= self.max_bytes => *t += len,
            _ => *total = Some(self.sweep()),
        }
    }

    /// Written beside its place and renamed in, so a crash leaves no half entry.
    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&self.dir)?;
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // It says which links and people the user saw: theirs alone to read.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(0o600);
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let written = options.open(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|()| std::fs::rename(&tmp, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    /// Delete what has expired, then the oldest entries until the directory
    /// is well under its budget. Returns the bytes left.
    fn sweep(&self) -> u64 {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return 0 };
        let now = SystemTime::now();
        let mut kept: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for file in dir.flatten() {
            let path = file.path();
            let Ok(meta) = file.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(now);
            let age = now.duration_since(modified).unwrap_or_default();
            // Ours are `<hash>.json`; a `.tmp` this old is what a crash left behind.
            let ours = path.extension().is_some_and(|e| e == "json");
            let stale_tmp = path.extension().is_some_and(|e| e == "tmp") && age > Duration::from_secs(60);
            if stale_tmp || (ours && age >= self.ttl) {
                let _ = std::fs::remove_file(&path);
            } else if ours {
                kept.push((modified, meta.len(), path));
            }
        }
        kept.sort();
        let mut total: u64 = kept.iter().map(|(_, len, _)| len).sum();
        // Below the budget by a margin, so the next entry does not sweep again.
        let goal = self.max_bytes / 4 * 3;
        for (_, len, path) in &kept {
            if total <= goal {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
        total
    }

    /// Delete every entry.
    pub fn clear(&self) {
        let mut total = self.total.lock().unwrap();
        if let Ok(dir) = std::fs::read_dir(&self.dir) {
            for file in dir.flatten() {
                let path = file.path();
                if path.extension().is_some_and(|e| e == "json" || e == "tmp") {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        *total = Some(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    fn files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).map(|d| d.flatten().map(|f| f.path()).collect()).unwrap_or_default()
    }

    #[test]
    fn entries_come_back_by_key_and_a_missing_directory_is_made() {
        let dir = TempDir::new();
        let cache = DiskCache::new(dir.path().join("cache"));
        assert_eq!(cache.get::<String>("avatar https://a.example/x.png"), None);
        cache.put("avatar https://a.example/x.png", &"data:image/png;base64,AAAA".to_string());
        cache.put("avatar https://a.example/y.png", &"data:image/png;base64,BBBB".to_string());
        assert_eq!(cache.get::<String>("avatar https://a.example/x.png").as_deref(), Some("data:image/png;base64,AAAA"));
        // Another handle on the directory (the next run) finds them.
        let again = DiskCache::new(dir.path().join("cache"));
        assert_eq!(again.get::<String>("avatar https://a.example/y.png").as_deref(), Some("data:image/png;base64,BBBB"));
        // The names say nothing about the URLs.
        assert!(files(&dir.path().join("cache")).iter().all(|p| !p.to_string_lossy().contains("example")));
        again.clear();
        assert!(files(&dir.path().join("cache")).is_empty());
        assert_eq!(again.get::<String>("avatar https://a.example/x.png"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let cache = DiskCache::new(dir.path().join("cache"));
        cache.put("k", &1u32);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join("cache")), 0o700);
        assert_eq!(mode(&cache.path("k")), 0o600);
    }

    #[test]
    fn expired_damaged_and_misplaced_entries_are_dropped() {
        let dir = TempDir::new();
        let cache = DiskCache::new(dir.path().to_path_buf());
        let old = Entry { key: "old".to_string(), at: now_ms() - TTL.as_millis() as i64 - 1, value: 1u32 };
        std::fs::write(cache.path("old"), serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(cache.get::<u32>("old"), None);
        assert!(!cache.path("old").exists(), "an expired entry is deleted when it is found");

        let future = Entry { key: "future".to_string(), at: now_ms() + 60_000, value: 1u32 };
        std::fs::write(cache.path("future"), serde_json::to_vec(&future).unwrap()).unwrap();
        assert_eq!(cache.get::<u32>("future"), None, "a clock that went backwards does not make an entry immortal");

        std::fs::write(cache.path("junk"), b"{not json").unwrap();
        assert_eq!(cache.get::<u32>("junk"), None);
        assert!(!cache.path("junk").exists());

        // An entry copied under another key's name is not served for that key.
        cache.put("a", &7u32);
        std::fs::copy(cache.path("a"), cache.path("b")).unwrap();
        assert_eq!(cache.get::<u32>("b"), None);
        assert_eq!(cache.get::<u32>("a"), Some(7));
        // The wrong shape for what was asked.
        assert_eq!(cache.get::<Vec<String>>("a"), None);
    }

    #[test]
    fn the_directory_stays_within_its_budget_and_the_oldest_go_first() {
        let dir = TempDir::new();
        let cache = DiskCache::with_limits(dir.path().to_path_buf(), 4000, 1000, TTL);
        let on_disk = || files(dir.path()).iter().map(|p| std::fs::metadata(p).unwrap().len()).sum::<u64>();
        let blob = "x".repeat(400);
        for i in 0..40 {
            cache.put(&format!("k{i}"), &blob);
            // Modification times order the entries; give them room to differ.
            std::thread::sleep(Duration::from_millis(3));
            assert!(on_disk() <= 4000, "{} bytes after entry {i}", on_disk());
        }
        assert_eq!(cache.get::<String>("k39").as_deref(), Some(blob.as_str()), "the newest survives");
        assert_eq!(cache.get::<String>("k0"), None, "the oldest went");
        // Too big to keep at all.
        cache.put("huge", &"y".repeat(2000));
        assert_eq!(cache.get::<String>("huge"), None);
        // A new handle counts what is there before adding to it.
        let again = DiskCache::with_limits(dir.path().to_path_buf(), 4000, 1000, TTL);
        for i in 0..10 {
            again.put(&format!("n{i}"), &blob);
        }
        assert!(on_disk() <= 4000);
        // Files that are not ours are left alone.
        std::fs::write(dir.path().join("README"), b"keep").unwrap();
        again.clear();
        assert_eq!(files(dir.path()), [dir.path().join("README")]);
    }

    #[test]
    fn a_sweep_removes_expired_entries_whatever_the_budget() {
        let dir = TempDir::new();
        let cache = DiskCache::with_limits(dir.path().to_path_buf(), 1_000_000, 1000, Duration::from_millis(30));
        cache.put("a", &1u32);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(cache.sweep(), 0);
        assert!(files(dir.path()).is_empty());
    }
}
