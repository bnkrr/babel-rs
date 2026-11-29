use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const FILE_BYTES: usize = 1024 * 1024;

/// The tracing subscriber holds its writer mutex for a whole formatted event.
pub(crate) struct RotatingLog {
    path: PathBuf,
    previous: PathBuf,
    current: Option<File>,
    bytes: usize,
}

impl RotatingLog {
    pub(crate) fn new(path: &Path) -> Self {
        let mut previous = path.as_os_str().to_owned();
        previous.push(".1");
        let mut log = Self {
            path: path.to_owned(),
            previous: previous.into(),
            current: None,
            bytes: 0,
        };
        if let Err(error) = log.open_current() {
            eprintln!(
                "cannot open Babel log {}: {error}; will retry on the next event",
                path.display()
            );
        }
        log
    }

    fn open_current(&mut self) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)?;
        file.try_lock()?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log must be a regular file",
            ));
        }
        // These two paths belong to this sink. Bring pre-existing oversized
        // logs back under the limit before accepting new events.
        if meta.len() > FILE_BYTES as u64 {
            file.set_len(FILE_BYTES as u64)?;
        }
        if let Ok(old) = self.previous.symlink_metadata()
            && old.is_file()
            && old.len() > FILE_BYTES as u64
        {
            fs::remove_file(&self.previous)?;
        }
        self.bytes = meta.len().min(FILE_BYTES as u64) as usize;
        self.current = Some(file);
        Ok(())
    }
}

impl Write for RotatingLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len().min(FILE_BYTES);
        if self.current.is_none() {
            self.open_current()?;
        }
        if self.bytes > FILE_BYTES - count {
            // Rename atomically replaces the previous generation. If opening
            // its successor fails, the next event retries without touching .1.
            fs::rename(&self.path, &self.previous)?;
            self.current = None;
            self.open_current()?;
        }
        let written = self
            .current
            .as_mut()
            .expect("opened above")
            .write(&bytes[..count])?;
        self.bytes += written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(()) // Writes go directly to the file.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            static ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "babel-log-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn full_records_rotate_at_limit_and_append_after_restart() {
        let dir = Directory::new();
        let path = dir.0.join("babel.log");
        let previous = dir.0.join("babel.log.1");
        let mut log = RotatingLog::new(&path);
        let almost_full = vec![b'a'; FILE_BYTES - 1];
        log.write_all(&almost_full).unwrap();
        drop(log);
        let mut log = RotatingLog::new(&path);
        log.write_all(b"b").unwrap();
        assert!(!previous.exists());
        log.write_all(b"next\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"next\n");
        assert_eq!(fs::metadata(&previous).unwrap().len(), FILE_BYTES as u64);
        assert_eq!(fs::read(previous).unwrap()[FILE_BYTES - 1], b'b');
    }

    #[test]
    fn oversized_event_and_repeated_rollovers_keep_only_two_segments() {
        let dir = Directory::new();
        let path = dir.0.join("current");
        let previous = dir.0.join("current.1");
        let mut log = RotatingLog::new(&path);
        let mut data = vec![b'a'; FILE_BYTES * 3 + 1];
        data[FILE_BYTES * 2..FILE_BYTES * 3].fill(b'b');
        data[FILE_BYTES * 3] = b'c';
        log.write_all(&data).unwrap();
        assert_eq!(fs::read(previous).unwrap(), vec![b'b'; FILE_BYTES]);
        assert_eq!(fs::read(path).unwrap(), b"c");
        assert_eq!(fs::read_dir(dir.0.as_path()).unwrap().count(), 2);
    }

    #[test]
    fn rotation_failure_preserves_bounds_and_recovers() {
        let dir = Directory::new();
        let path = dir.0.join("current");
        let previous = dir.0.join("current.1");
        let mut log = RotatingLog::new(&path);
        log.write_all(&vec![0; FILE_BYTES]).unwrap();
        fs::create_dir(&previous).unwrap();
        assert!(log.write_all(b"overflow").is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), FILE_BYTES as u64);
        fs::remove_dir(previous).unwrap();
        log.write_all(b"recovered").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"recovered");
    }
}
