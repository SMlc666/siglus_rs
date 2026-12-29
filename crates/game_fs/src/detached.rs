//! A single owner-opened resource with independent worker-safe logical cursors.
//! No provider callbacks or path lookups are retained after acquisition.

use super::ReadSeek;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct DetachedReadSource {
    inner: Arc<Mutex<Box<dyn ReadSeek + Send>>>,
    length: u64,
}

impl std::fmt::Debug for DetachedReadSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetachedReadSource")
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

impl DetachedReadSource {
    pub(super) fn new(mut file: Box<dyn ReadSeek + Send>) -> io::Result<Self> {
        let length = file.seek(SeekFrom::End(0))?;
        if file.seek(SeekFrom::Start(0))? != 0 {
            return Err(io::Error::other("detached resource is not seekable"));
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(file)),
            length,
        })
    }

    pub fn len(&self) -> u64 {
        self.length
    }
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Each cursor starts at zero and can be passed to a decoder worker.
    pub fn cursor(&self) -> DetachedReadCursor {
        DetachedReadCursor {
            source: self.clone(),
            position: 0,
        }
    }
}

pub struct DetachedReadCursor {
    source: DetachedReadSource,
    position: u64,
}

impl Read for DetachedReadCursor {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let count = (dst.len() as u64).min(self.source.length - self.position) as usize;
        if count == 0 {
            return Ok(0);
        }
        let mut file = self
            .source
            .inner
            .lock()
            .map_err(|_| io::Error::other("detached resource lock poisoned"))?;
        if file.seek(SeekFrom::Start(self.position))? != self.position {
            return Err(io::Error::other(
                "detached resource seek did not reach requested position",
            ));
        }
        let read = file.read(&mut dst[..count])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "detached resource truncated",
            ));
        }
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for DetachedReadCursor {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let next = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.source.length.checked_add_signed(offset),
        }
        .filter(|position| *position <= self.source.length)
        .ok_or(io::ErrorKind::InvalidInput)?;
        self.position = next;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[cfg(target_os = "linux")]
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TrackedReader {
        cursor: Cursor<Vec<u8>>,
        drops: Arc<AtomicUsize>,
    }
    impl Read for TrackedReader {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            self.cursor.read(dst)
        }
    }
    impl Seek for TrackedReader {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.cursor.seek(from)
        }
    }
    impl Drop for TrackedReader {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn independent_cursors_survive_owner_and_close_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let source = DetachedReadSource::new(Box::new(TrackedReader {
            cursor: Cursor::new(b"abcdef".to_vec()),
            drops: drops.clone(),
        }))
        .unwrap();
        assert_eq!(source.len(), 6);
        let mut left = source.cursor();
        let mut right = source.cursor();
        drop(source);
        let worker = std::thread::spawn(move || {
            right.seek(SeekFrom::End(-2)).unwrap();
            let mut out = [0; 2];
            right.read_exact(&mut out).unwrap();
            assert_eq!(&out, b"ef");
            assert_eq!(right.read(&mut out).unwrap(), 0);
        });
        let mut out = [0; 2];
        left.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"ab");
        worker.join().unwrap();
        left.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"cd");
        assert_eq!(
            left.seek(SeekFrom::Current(-5)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            left.seek(SeekFrom::End(1)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(left.seek(SeekFrom::Current(0)).unwrap(), 4);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(left);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    struct RefusingProvider;
    impl crate::GameFsProvider for RefusingProvider {
        fn read(&self, _: &std::path::Path) -> io::Result<Vec<u8>> {
            panic!("read fallback")
        }
        fn write(&self, _: &std::path::Path, _: &[u8]) -> io::Result<()> {
            panic!("write fallback")
        }
        fn create_dir_all(&self, _: &std::path::Path) -> io::Result<()> {
            panic!("directory fallback")
        }
        fn remove_file(&self, _: &std::path::Path) -> io::Result<()> {
            panic!("remove fallback")
        }
        fn remove_dir_all(&self, _: &std::path::Path) -> io::Result<()> {
            panic!("directory fallback")
        }
        fn read_dir(&self, _: &std::path::Path) -> io::Result<crate::ReadDir> {
            panic!("directory fallback")
        }
        fn is_file(&self, _: &std::path::Path) -> bool {
            panic!("file fallback")
        }
        fn is_dir(&self, _: &std::path::Path) -> bool {
            panic!("directory fallback")
        }
        fn file_len(&self, _: &std::path::Path) -> io::Result<u64> {
            panic!("stat fallback")
        }
        fn open(&self, _: &std::path::Path) -> io::Result<Box<dyn ReadSeek>> {
            panic!("open fallback")
        }
        fn canonicalize(&self, _: &std::path::Path) -> io::Result<std::path::PathBuf> {
            panic!("canonicalize fallback")
        }
    }

    #[test]
    fn missing_scope_and_old_provider_never_fall_back_to_path_open() {
        let path = std::path::Path::new("non-detached.mpg");
        assert_eq!(
            crate::open_detached_read(path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        crate::with_provider(Arc::new(RefusingProvider), || {
            assert_eq!(
                crate::open_detached_read(path).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_64bit_cursor_and_truncation_are_real_io() {
        let path =
            std::env::temp_dir().join(format!("siglus-detached-read-{}", std::process::id()));
        let mut writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let high = (2u64 << 30) + 41;
        writer.write_all(b"ab").unwrap();
        writer.seek(SeekFrom::Start(high)).unwrap();
        writer.write_all(b"xy").unwrap();
        let source =
            DetachedReadSource::new(Box::new(std::fs::File::open(&path).unwrap())).unwrap();
        let mut left = source.cursor();
        let mut right = source.cursor();
        right.seek(SeekFrom::Start(high)).unwrap();
        let mut out = [0; 2];
        left.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"ab");
        right.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"xy");
        writer.set_len(2).unwrap();
        right.seek(SeekFrom::Start(high)).unwrap();
        assert_eq!(
            right.read(&mut out).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(right.seek(SeekFrom::Current(0)).unwrap(), high);
        drop((source, left, right, writer));
        std::fs::remove_file(path).unwrap();
    }
}
