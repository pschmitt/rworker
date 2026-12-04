//! The console access token, cached between requests. Every request needs
//! it, and re-reading the file each time is wasted I/O.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A rotation that keeps the file's mtime and size is picked up after this.
const MAX_AGE: Duration = Duration::from_secs(5);

type Stamp = (u64, u64, i64, i64, u64);

struct Entry {
    path: PathBuf,
    stamp: Stamp,
    read_at: Instant,
    token: String,
}

static CACHE: Mutex<Option<Entry>> = Mutex::new(None);

/// The contents of the token file at `path`. The cached copy is reused while
/// the file's (device, inode, mtime, size) are unchanged and it is younger
/// than five seconds.
pub(super) fn read(path: &Path) -> io::Result<String> {
    read_cached(&CACHE, path, MAX_AGE)
}

fn read_cached(cache: &Mutex<Option<Entry>>, path: &Path, max_age: Duration) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    let stamp = (
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.size(),
    );
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = cache.as_ref()
        && entry.path == path
        && entry.stamp == stamp
        && entry.read_at.elapsed() < max_age
    {
        return Ok(entry.token.clone());
    }
    let token = fs::read_to_string(path)?;
    *cache = Some(Entry {
        path: path.to_owned(),
        stamp,
        read_at: Instant::now(),
        token: token.clone(),
    });
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rereads_on_change_or_age() {
        let dir = std::env::temp_dir().join(format!("rworker-token-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("token");
        let cache = Mutex::new(None);
        let long = Duration::from_secs(3600);
        fs::write(&path, "aaaa").unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(read_cached(&cache, &path, long).unwrap(), "aaaa");

        // Same size and mtime: the cached copy is served within its age...
        fs::write(&path, "bbbb").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(read_cached(&cache, &path, long).unwrap(), "aaaa");
        // ...and replaced once it is too old.
        assert_eq!(read_cached(&cache, &path, Duration::ZERO).unwrap(), "bbbb");

        // A different size is noticed at once.
        fs::write(&path, "cccccc").unwrap();
        assert_eq!(read_cached(&cache, &path, long).unwrap(), "cccccc");

        // A replaced file (new inode) too.
        let other = dir.join("other");
        fs::write(&other, "dddddd").unwrap();
        fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(fs::metadata(&path).unwrap().modified().unwrap())
            .unwrap();
        fs::rename(&other, &path).unwrap();
        assert_eq!(read_cached(&cache, &path, long).unwrap(), "dddddd");

        fs::remove_file(&path).unwrap();
        assert!(read_cached(&cache, &path, long).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
