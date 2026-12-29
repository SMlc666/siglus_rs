//! File access for the game engines.
//!
//! On native targets every function is a thin wrapper around `std::fs`.  On
//! the web (`wasm32-unknown-unknown`) there is no filesystem: the launcher
//! page indexes the folder the user picked and exposes it through the same
//! synchronous JavaScript functions the Siglus web port already uses
//! (`siglusFileExists`, `siglusReadFile`, `siglusListDir`), plus
//! `gameFsWrite`/`gameFsRemove` for save data.  Paths are then relative to
//! the selected game root and use `/` separators.

use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

mod detached;
pub use detached::{DetachedReadCursor, DetachedReadSource};

/// A readable, seekable file.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// One directory entry, shaped like [`std::fs::DirEntry`].
#[derive(Debug, Clone)]
pub struct DirEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

impl DirEntry {
    pub fn new(path: PathBuf, name: String, is_dir: bool) -> Self {
        Self { path, name, is_dir }
    }

    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn file_name(&self) -> std::ffi::OsString {
        self.name.clone().into()
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub fn is_file(&self) -> bool {
        !self.is_dir
    }
}

pub type ReadDir = std::vec::IntoIter<io::Result<DirEntry>>;

/// Type of an entry reported by a scoped provider's metadata lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    File,
    Directory,
}

/// Pluggable filesystem provider (for example Urgal VFS / Android SAF).
pub trait GameFsProvider: Send + Sync {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn remove_dir_all(&self, path: &Path) -> io::Result<()>;
    fn read_dir(&self, path: &Path) -> io::Result<ReadDir>;
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;

    /// Return `None` for an absent path, not for a failed metadata lookup.
    /// Providers with typed metadata errors should override this compatibility default.
    fn path_kind(&self, path: &Path) -> io::Result<Option<PathKind>> {
        Ok(if self.is_file(path) {
            Some(PathKind::File)
        } else if self.is_dir(path) {
            Some(PathKind::Directory)
        } else {
            None
        })
    }

    fn file_len(&self, path: &Path) -> io::Result<u64>;
    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>>;
    /// Optional owner-opened capability: a seekable regular resource that
    /// remains readable after the scoped provider and its callbacks are gone.
    /// Providers that cannot transfer native ownership must refuse.
    fn open_detached_read(&self, _path: &Path) -> io::Result<Box<dyn ReadSeek + Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

static GLOBAL_PROVIDER: std::sync::Mutex<Option<std::sync::Arc<dyn GameFsProvider>>> =
    std::sync::Mutex::new(None);

#[derive(Clone)]
enum FoldedDirEntry {
    Unique(PathBuf, bool),
    Ambiguous,
}

#[derive(Default)]
struct ScopedPathCache {
    provider: Option<std::sync::Weak<dyn GameFsProvider>>,
    dir_entries: std::collections::HashMap<PathBuf, Option<std::collections::HashMap<String, FoldedDirEntry>>>,
    resolved: std::collections::HashMap<PathBuf, Option<(PathBuf, bool)>>,
}

impl ScopedPathCache {
    fn sync_provider(&mut self, provider: &std::sync::Arc<dyn GameFsProvider>) {
        let same = self.provider.as_ref().is_some_and(|w| {
            w.strong_count() > 0 && std::sync::Weak::ptr_eq(w, &std::sync::Arc::downgrade(provider))
        });
        if !same {
            self.provider = Some(std::sync::Arc::downgrade(provider));
            self.dir_entries.clear();
            self.resolved.clear();
        }
    }

    fn invalidate(&mut self) {
        self.dir_entries.clear();
        self.resolved.clear();
    }
}

const SCOPED_PATH_CACHE_LIMIT: usize = 4096;

thread_local! {
    static SCOPED_PROVIDER: std::cell::RefCell<Option<std::sync::Arc<dyn GameFsProvider>>> =
        const { std::cell::RefCell::new(None) };
    static SCOPED_PATH_CACHE: std::cell::RefCell<ScopedPathCache> =
        std::cell::RefCell::new(ScopedPathCache::default());
}

fn invalidate_scoped_path_cache() {
    SCOPED_PATH_CACHE.with(|cache| cache.borrow_mut().invalidate());
}

/// Set or clear a process-wide fallback [`GameFsProvider`].
/// Scoped providers installed via [`with_provider`] take precedence on their thread.
pub fn set_global_provider(provider: Option<std::sync::Arc<dyn GameFsProvider>>) {
    if let Ok(mut guard) = GLOBAL_PROVIDER.lock() {
        *guard = provider;
    }
}

/// Execute `f` with `provider` active for all `game_fs` calls on the current thread.
pub fn with_provider<R>(provider: std::sync::Arc<dyn GameFsProvider>, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<std::sync::Arc<dyn GameFsProvider>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            SCOPED_PROVIDER.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = SCOPED_PROVIDER.with(|slot| slot.borrow_mut().replace(provider));
    let _guard = Guard(prev);
    f()
}

/// Returns true only for an explicit caller-owned scope, not the desktop
/// default or another thread's provider.
pub fn scoped_provider_active() -> bool {
    SCOPED_PROVIDER.with(|slot| slot.borrow().is_some())
}

/// Acquire a detached resource exclusively from the active scoped provider.
/// No global provider, path-based fallback, or full-resource read is allowed.
pub fn open_detached_read(path: &Path) -> io::Result<DetachedReadSource> {
    let provider = SCOPED_PROVIDER
        .with(|slot| slot.borrow().clone())
        .ok_or(io::ErrorKind::Unsupported)?;
    DetachedReadSource::new(provider.open_detached_read(path)?)
}

fn cached_dir_entry(
    provider: &std::sync::Arc<dyn GameFsProvider>,
    dir: &Path,
    folded: &str,
) -> io::Result<Option<FoldedDirEntry>> {
    let cached = SCOPED_PATH_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_provider(provider);
        cache.dir_entries.get(dir).map(|opt| {
            opt.as_ref().and_then(|map| map.get(folded).cloned())
        })
    });
    if let Some(hit) = cached {
        return Ok(hit);
    }

    if provider.path_kind(dir)? != Some(PathKind::Directory) {
        SCOPED_PATH_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync_provider(provider);
            if cache.dir_entries.len() >= 1024 {
                cache.dir_entries.clear();
            }
            cache.dir_entries.insert(dir.to_path_buf(), None);
        });
        return Ok(None);
    }

    let mut map: std::collections::HashMap<String, FoldedDirEntry> = std::collections::HashMap::new();
    for entry in provider.read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(|s| s.to_lowercase()) else {
            continue;
        };
        let is_dir = entry.is_dir();
        let entry_path = entry.path();
        map.entry(name)
            .and_modify(|existing| *existing = FoldedDirEntry::Ambiguous)
            .or_insert(FoldedDirEntry::Unique(entry_path, is_dir));
    }
    let result = map.get(folded).cloned();
    SCOPED_PATH_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_provider(provider);
        if cache.dir_entries.len() >= 1024 {
            cache.dir_entries.clear();
        }
        cache.dir_entries.insert(dir.to_path_buf(), Some(map));
    });
    Ok(result)
}

fn resolve_scoped_case_insensitive_with_kind(path: &Path) -> io::Result<Option<(PathBuf, bool)>> {
    let provider = SCOPED_PROVIDER
        .with(|slot| slot.borrow().clone())
        .ok_or(io::ErrorKind::Unsupported)?;

    if let Some(hit) = SCOPED_PATH_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_provider(&provider);
        cache.resolved.get(path).cloned()
    }) {
        return Ok(hit);
    }

    let result = if let Some(kind) = provider.path_kind(path)? {
        Some((path.to_owned(), kind == PathKind::File))
    } else {
        let mut suffix = Vec::new();
        let mut parent = path;
        loop {
            let (Some(base), Some(name)) = (parent.parent(), parent.file_name()) else {
                SCOPED_PATH_CACHE.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    cache.sync_provider(&provider);
                    if cache.resolved.len() >= SCOPED_PATH_CACHE_LIMIT {
                        cache.resolved.clear();
                    }
                    cache.resolved.insert(path.to_path_buf(), None);
                });
                return Ok(None);
            };
            suffix.push(name);
            parent = base;
            if provider.path_kind(parent)? == Some(PathKind::Directory) {
                break;
            }
        }
        let mut resolved = parent.to_path_buf();
        let mut resolved_is_file = false;
        let mut found_all = true;
        for name in suffix.into_iter().rev() {
            let candidate = resolved.join(name);
            if let Some(kind) = provider.path_kind(&candidate)? {
                resolved = candidate;
                resolved_is_file = kind == PathKind::File;
                continue;
            }
            let Some(name_str) = name.to_str() else {
                found_all = false;
                break;
            };
            let folded = name_str.to_lowercase();
            match cached_dir_entry(&provider, &resolved, &folded)? {
                Some(FoldedDirEntry::Unique(entry_path, is_dir)) => {
                    resolved = entry_path;
                    resolved_is_file = !is_dir;
                }
                Some(FoldedDirEntry::Ambiguous) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ambiguous path spelling",
                    ));
                }
                None => {
                    found_all = false;
                    break;
                }
            }
        }
        found_all.then_some((resolved, resolved_is_file))
    };

    SCOPED_PATH_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_provider(&provider);
        if cache.resolved.len() >= SCOPED_PATH_CACHE_LIMIT {
            cache.resolved.clear();
        }
        cache.resolved.insert(path.to_path_buf(), result.clone());
    });
    Ok(result)
}

/// Resolve a path through the current scoped provider without touching OS fs.
/// Match exact leaf names first, then a single case-insensitive spelling.
pub fn resolve_scoped_case_insensitive(path: &Path) -> io::Result<Option<PathBuf>> {
    Ok(resolve_scoped_case_insensitive_with_kind(path)?.map(|(p, _)| p))
}

/// Resolve an existing file through the current scoped provider without an extra
/// `is_file` round-trip.
pub fn resolve_scoped_case_insensitive_file(path: &Path) -> io::Result<Option<PathBuf>> {
    Ok(resolve_scoped_case_insensitive_with_kind(path)?
        .and_then(|(p, is_file)| is_file.then_some(p)))
}

fn active_provider() -> Option<std::sync::Arc<dyn GameFsProvider>> {
    if let Some(p) = SCOPED_PROVIDER.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    GLOBAL_PROVIDER.lock().ok().and_then(|g| g.clone())
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use super::*;
    use std::fs;

    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        if let Some(p) = active_provider() {
            return p.read(path);
        }
        fs::read(path)
    }

    pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some(p) = active_provider() {
            invalidate_scoped_path_cache();
            return p.write(path, bytes);
        }
        fs::write(path, bytes)
    }

    pub fn create_dir_all(path: &Path) -> io::Result<()> {
        if let Some(p) = active_provider() {
            invalidate_scoped_path_cache();
            return p.create_dir_all(path);
        }
        fs::create_dir_all(path)
    }

    pub fn remove_file(path: &Path) -> io::Result<()> {
        if let Some(p) = active_provider() {
            invalidate_scoped_path_cache();
            return p.remove_file(path);
        }
        fs::remove_file(path)
    }

    pub fn remove_dir_all(path: &Path) -> io::Result<()> {
        if let Some(p) = active_provider() {
            invalidate_scoped_path_cache();
            return p.remove_dir_all(path);
        }
        fs::remove_dir_all(path)
    }

    pub fn read_dir(path: &Path) -> io::Result<ReadDir> {
        if let Some(p) = active_provider() {
            return p.read_dir(path);
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            out.push(entry.map(|entry| DirEntry {
                path: entry.path(),
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    || entry.path().is_dir(),
            }));
        }
        Ok(out.into_iter())
    }

    pub fn is_file(path: &Path) -> bool {
        if let Some(p) = active_provider() {
            return p.is_file(path);
        }
        path.is_file()
    }

    pub fn is_dir(path: &Path) -> bool {
        if let Some(p) = active_provider() {
            return p.is_dir(path);
        }
        path.is_dir()
    }

    pub fn file_len(path: &Path) -> io::Result<u64> {
        if let Some(p) = active_provider() {
            return p.file_len(path);
        }
        Ok(fs::metadata(path)?.len())
    }

    pub fn open(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        if let Some(p) = active_provider() {
            return p.open(path);
        }
        Ok(Box::new(fs::File::open(path)?))
    }

    pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
        if let Some(p) = active_provider() {
            return p.canonicalize(path);
        }
        fs::canonicalize(path)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use super::*;
    use js_sys::{Array, Uint8Array};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = siglusFileExists)]
        fn js_exists(path: &str) -> bool;
        #[wasm_bindgen(catch, js_name = siglusReadFile)]
        fn js_read(path: &str) -> Result<Uint8Array, JsValue>;
        #[wasm_bindgen(js_name = siglusListDir)]
        fn js_list(path: &str) -> Array;
        #[wasm_bindgen(catch, js_name = gameFsWrite)]
        fn js_write(path: &str, bytes: &[u8]) -> Result<(), JsValue>;
        #[wasm_bindgen(catch, js_name = gameFsRemove)]
        fn js_remove(path: &str) -> Result<(), JsValue>;
    }

    /// Relative `/`-separated form used by the page's file index.
    pub(crate) fn key(path: &Path) -> String {
        let text = path.to_string_lossy().replace('\\', "/");
        let mut parts: Vec<&str> = Vec::new();
        for part in text.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        parts.join("/")
    }

    fn js_error(error: JsValue) -> io::Error {
        let text = error
            .as_string()
            .or_else(|| js_sys::Error::from(error).message().as_string())
            .unwrap_or_else(|| "JavaScript error".to_owned());
        io::Error::other(text)
    }

    fn not_found(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} not found", path.display()),
        )
    }

    fn children(key: &str) -> Vec<String> {
        js_list(key)
            .iter()
            .filter_map(|value| value.as_string())
            .collect()
    }

    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        let key = key(path);
        if !js_exists(&key) {
            return Err(not_found(path));
        }
        Ok(js_read(&key).map_err(js_error)?.to_vec())
    }

    pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
        js_write(&key(path), bytes).map_err(js_error)
    }

    pub fn create_dir_all(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn remove_file(path: &Path) -> io::Result<()> {
        js_remove(&key(path)).map_err(js_error)
    }

    pub fn remove_dir_all(path: &Path) -> io::Result<()> {
        let key = key(path);
        for child in children(&key) {
            let child = if key.is_empty() {
                child
            } else {
                format!("{key}/{child}")
            };
            let child = Path::new(&child);
            if is_dir(child) {
                remove_dir_all(child)?;
            } else {
                remove_file(child)?;
            }
        }
        Ok(())
    }

    pub fn read_dir(path: &Path) -> io::Result<ReadDir> {
        if !is_dir(path) {
            return Err(not_found(path));
        }
        let key = key(path);
        let out: Vec<_> = children(&key)
            .into_iter()
            .map(|name| {
                let child = path.join(&name);
                let is_dir = !js_exists(&super::imp::key(&child));
                Ok(DirEntry {
                    path: child,
                    name,
                    is_dir,
                })
            })
            .collect();
        Ok(out.into_iter())
    }

    pub fn is_file(path: &Path) -> bool {
        let key = key(path);
        !key.is_empty() && js_exists(&key)
    }

    pub fn is_dir(path: &Path) -> bool {
        let key = key(path);
        key.is_empty() || (!js_exists(&key) && js_list(&key).length() > 0)
    }

    pub fn file_len(path: &Path) -> io::Result<u64> {
        Ok(read(path)?.len() as u64)
    }

    pub fn open(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(io::Cursor::new(read(path)?)))
    }

    pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
        let key = key(path);
        if key.is_empty() || js_exists(&key) || is_dir(path) {
            Ok(PathBuf::from(key))
        } else {
            Err(not_found(path))
        }
    }
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    imp::read(path.as_ref())
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    imp::write(path.as_ref(), bytes.as_ref())
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    imp::create_dir_all(path.as_ref())
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    imp::remove_file(path.as_ref())
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    imp::remove_dir_all(path.as_ref())
}

pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    imp::read_dir(path.as_ref())
}

pub fn is_file(path: impl AsRef<Path>) -> bool {
    imp::is_file(path.as_ref())
}

pub fn is_dir(path: impl AsRef<Path>) -> bool {
    imp::is_dir(path.as_ref())
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    is_file(path.as_ref()) || is_dir(path.as_ref())
}

pub fn file_len(path: impl AsRef<Path>) -> io::Result<u64> {
    imp::file_len(path.as_ref())
}

pub fn open(path: impl AsRef<Path>) -> io::Result<Box<dyn ReadSeek>> {
    imp::open(path.as_ref())
}

pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    imp::canonicalize(path.as_ref())
}

static HOST_FONTS: std::sync::Mutex<Vec<std::sync::Arc<Vec<u8>>>> =
    std::sync::Mutex::new(Vec::new());

/// Registers a font file supplied by the host app (for example the system
/// CJK font on iOS, or a font the web page downloaded).  Engines try host
/// fonts before their built-in lists of system font paths.
pub fn add_host_font(bytes: Vec<u8>) {
    if let Ok(mut fonts) = HOST_FONTS.lock() {
        fonts.push(std::sync::Arc::new(bytes));
    }
}

/// Registers a host font by path (read with `std::fs`, not the game index).
pub fn add_host_font_path(path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        add_host_font(std::fs::read(path)?);
        Ok(())
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        add_host_font(read(path)?);
        Ok(())
    }
}

/// Fonts registered with [`add_host_font`], oldest first.
pub fn host_fonts() -> Vec<std::sync::Arc<Vec<u8>>> {
    HOST_FONTS
        .lock()
        .map(|fonts| fonts.clone())
        .unwrap_or_default()
}

/// Well-known CJK system font files on Android.
pub const ANDROID_CJK_FONTS: &[&str] = &[
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSerifCJK-Regular.ttc",
    "/system/fonts/DroidSansJapanese.ttf",
    "/system/fonts/DroidSansFallbackFull.ttf",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Reads at most `len` bytes from the start of a file.
pub fn read_head(path: impl AsRef<Path>, len: usize) -> Vec<u8> {
    let mut head = Vec::with_capacity(len);
    if let Ok(file) = open(path) {
        let _ = file.take(len as u64).read_to_end(&mut head);
    }
    head
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_round_trip() {
        let dir = std::env::temp_dir().join(format!("game-fs-{}", std::process::id()));
        let _ = remove_dir_all(&dir);
        create_dir_all(dir.join("sub")).unwrap();
        write(dir.join("sub/a.bin"), b"hello").unwrap();
        assert!(is_dir(dir.join("sub")));
        assert!(is_file(dir.join("sub/a.bin")));
        assert_eq!(read_head(dir.join("sub/a.bin"), 2), b"he");
        let names: Vec<_> = read_dir(dir.join("sub"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("a.bin")]);
        remove_dir_all(&dir).unwrap();
        assert!(!exists(&dir));
    }
}
