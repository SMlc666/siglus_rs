//! Native MPEG readers own their access capability. A hosted source never
//! opens its display path on a decoder thread, including seek/restart.
use super::{fs, require_native_movie_io};
use anyhow::{Context, Result};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(super) enum MpegSource {
    Standalone(PathBuf),
    Scoped {
        path: PathBuf,
        source: game_fs::DetachedReadSource,
    },
}

impl MpegSource {
    pub(super) fn acquire(path: &Path) -> Result<Self> {
        if game_fs::scoped_provider_active() {
            let source = game_fs::open_detached_read(path)
                .with_context(|| format!("open detached MPEG resource: {}", path.display()))?;
            return Ok(Self::Scoped {
                path: path.to_owned(),
                source,
            });
        }
        Ok(Self::Standalone(path.to_owned()))
    }
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Standalone(path) | Self::Scoped { path, .. } => path,
        }
    }
    pub(super) fn is_scoped(&self) -> bool {
        matches!(self, Self::Scoped { .. })
    }
    pub(super) fn open(&self) -> Result<MpegReader> {
        match self {
            Self::Standalone(path) => {
                require_native_movie_io()?;
                Ok(MpegReader::Standalone(fs::File::open(path).with_context(
                    || format!("open MPEG file: {}", path.display()),
                )?))
            }
            Self::Scoped { source, .. } => Ok(MpegReader::Scoped {
                cursor: source.cursor(),
                length: source.len(),
            }),
        }
    }
    pub(super) fn len(&self) -> Result<u64> {
        match self {
            Self::Standalone(path) => {
                require_native_movie_io()?;
                Ok(fs::metadata(path)?.len())
            }
            Self::Scoped { source, .. } => Ok(source.len()),
        }
    }
    pub(super) fn prefix(&self, max_len: usize) -> Result<Vec<u8>> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if let Self::Standalone(path) = self {
            let mut out = super::read_movie_bytes(path)?;
            out.truncate(max_len.min(out.len()));
            return Ok(out);
        }
        let mut file = self.open()?;
        let mut out = vec![0u8; max_len.max(1)];
        let read = file.read(&mut out)?;
        out.truncate(read);
        Ok(out)
    }
}

pub(super) enum MpegReader {
    Standalone(fs::File),
    Scoped {
        cursor: game_fs::DetachedReadCursor,
        length: u64,
    },
}
impl MpegReader {
    pub(super) fn len(&self) -> io::Result<u64> {
        match self {
            Self::Standalone(file) => Ok(file.metadata()?.len()),
            Self::Scoped { length, .. } => Ok(*length),
        }
    }
}
impl Read for MpegReader {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Standalone(file) => file.read(dst),
            Self::Scoped { cursor, .. } => cursor.read(dst),
        }
    }
}
impl Seek for MpegReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Standalone(file) => file.seek(from),
            Self::Scoped { cursor, .. } => cursor.seek(from),
        }
    }
}
