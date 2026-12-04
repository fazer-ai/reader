//! On-disk cache of LLM preprocessing results, so reading the same text
//! again does not call the LLM again.
//!
//! Lives in the app data directory, under [`CACHE_DIR_NAME`], outside the
//! only path the webview may read (`$APPDATA/audio/**`). One file per entry,
//! named by its key: the SHA-256 of the normalized chunk text, the hash of
//! the effective system prompt, the model, the full completion URL (path
//! and query included, since they can select a deployment), the hash of the
//! API key in use and [`FORMAT_VERSION`]. A change to any of them is a miss.
//!
//! Only output that passed validation is stored, never a rejected output or
//! a fallback. Entries expire after [`DEFAULT_MAX_AGE`]; past
//! [`DEFAULT_MAX_BYTES`] the least recently used are evicted (a hit touches
//! the file's modification time). Writes go through a temp file and a
//! rename, so a reader never sees half an entry; an unreadable entry is
//! deleted and counts as a miss.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// Subdirectory of the app data directory.
pub const CACHE_DIR_NAME: &str = "preprocess-cache";
pub const DEFAULT_MAX_BYTES: u64 = 50 * 1024 * 1024;
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Part of every key: bumping it (new validation rules, new entry layout)
/// turns every old entry into a miss.
pub const FORMAT_VERSION: u32 = 1;

const ENTRY_EXT: &str = "entry";
const TMP_EXT: &str = "tmp";
/// First line of an entry file.
const MAGIC: &str = "fazer.ai-reader-preprocess-cache";
/// Eviction trims the cache to this fraction of its limit, so it does not
/// run again on the very next write.
const EVICT_TO_PERCENT: u64 = 90;
/// A temp file older than this was left by a crash: removed on eviction.
const STALE_TMP_AGE: Duration = Duration::from_secs(60 * 60);
/// Expired entries are swept on first use and then at most this often,
/// whatever the cache's size.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// An entry's header (magic, version, creation time) fits in this.
const HEADER_BYTES: usize = 128;
/// Largest entry written or read back: a rewritten chunk takes a few KB,
/// so anything bigger at a key was not written by this cache.
const MAX_ENTRY_BYTES: u64 = 256 * 1024;

/// What identifies a preprocessing result besides the text.
pub struct KeyParts<'a> {
    /// The system prompt actually sent (the default one when not edited).
    pub system_prompt: &'a str,
    pub model: &'a str,
    /// The completion URL actually requested.
    pub endpoint: &'a str,
    /// The API key sent, if any: a key can select the tenant. Only its
    /// hash goes into the key.
    pub credential: Option<&'a str>,
}

/// Whitespace-normalized text, so spacing differences still hit.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The cache key of `text` under `parts`, as 64 hex characters.
pub fn cache_key(text: &str, parts: &KeyParts) -> String {
    let prompt_hash = Sha256::digest(parts.system_prompt.as_bytes());
    let mut hasher = Sha256::new();
    // Each field is length-prefixed, so no two field lists hash the same.
    let mut field = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(&FORMAT_VERSION.to_le_bytes());
    field(normalize(text).as_bytes());
    field(&prompt_hash);
    field(parts.model.trim().as_bytes());
    field(parts.endpoint.as_bytes());
    match parts.credential.filter(|c| !c.is_empty()) {
        Some(credential) => field(&Sha256::digest(credential.as_bytes())),
        None => field(b""),
    }
    hex(&hasher.finalize())
}

/// Why a clear did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearError {
    /// The directory could not be listed.
    Unreadable(String),
    /// This many files (entries or temp files) could not be deleted.
    Left(u64),
}

/// Size of the cache on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub bytes: u64,
    pub entries: u64,
}

pub struct PreprocessCache {
    dir: PathBuf,
    max_bytes: u64,
    max_age: Duration,
    /// Bytes on disk as last counted plus what this process wrote since,
    /// `None` until the first write counts the directory. Writes, eviction,
    /// clear and every inspect-then-delete (expiry, unreadable entries) run
    /// under this lock, so a deletion never hits a rewrite made after the
    /// inspection.
    approx_bytes: Mutex<Option<u64>>,
    /// Bumped by every clear: a write whose completion began before it is
    /// dropped (checked under `approx_bytes`).
    generation: AtomicU64,
    /// When expired entries were last swept; `None` until the first use.
    last_sweep: Mutex<Option<Instant>>,
    /// Runs between the inspection and the deletion of [`Self::remove_if`].
    #[cfg(test)]
    before_remove: Mutex<Option<Box<dyn Fn() + Send>>>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn is_key(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

struct EntryFile {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

impl PreprocessCache {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_limits(dir, DEFAULT_MAX_BYTES, DEFAULT_MAX_AGE)
    }

    pub fn with_limits(dir: PathBuf, max_bytes: u64, max_age: Duration) -> Self {
        Self {
            dir,
            max_bytes,
            max_age,
            approx_bytes: Mutex::new(None),
            generation: AtomicU64::new(0),
            last_sweep: Mutex::new(None),
            #[cfg(test)]
            before_remove: Mutex::new(None),
        }
    }

    /// The current generation: pass it to [`PreprocessCache::put_since`]
    /// for a result computed from now on.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Deletes entries created more than `max_age` ago (and unreadable
    /// ones), if no sweep ran in the last [`SWEEP_INTERVAL`]. Runs on first
    /// use, so at every app start.
    pub fn sweep_if_due(&self) {
        {
            let mut last = self.last_sweep.lock().unwrap_or_else(|p| p.into_inner());
            if last.is_some_and(|at| at.elapsed() < SWEEP_INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
        }
        self.sweep_expired();
    }

    fn sweep_expired(&self) {
        self.remove_stale_temp_files();
        for file in self.scan() {
            self.remove_if(&file.path, |path| {
                read_created(path).is_none_or(|created| self.expired(created))
            });
        }
    }

    fn expired(&self, created: u64) -> bool {
        now_secs().saturating_sub(created) > self.max_age.as_secs()
    }

    /// Deletes `path` if `stale` holds for what is on disk now. The check
    /// and the deletion run under the write lock: an entry rewritten after
    /// an earlier look is judged again, and kept.
    fn remove_if(&self, path: &Path, stale: impl FnOnce(&Path) -> bool) -> bool {
        let _writes = self.approx_bytes.lock().unwrap_or_else(|p| p.into_inner());
        if !stale(path) {
            return false;
        }
        #[cfg(test)]
        if let Some(hook) = self
            .before_remove
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            hook();
        }
        self.remove_file(path)
    }

    fn entry_path(&self, key: &str) -> Option<PathBuf> {
        is_key(key).then(|| self.dir.join(format!("{key}.{ENTRY_EXT}")))
    }

    /// The stored text for `key`, or `None` (miss, expired or unreadable;
    /// the last two are deleted). A hit marks the entry as recently used.
    pub fn get(&self, key: &str) -> Option<String> {
        let path = self.entry_path(key)?;
        let raw = match read_entry(&path) {
            EntryRead::Bytes(raw) => Some(raw),
            EntryRead::Missing => return None,
            EntryRead::Unusable => None,
        };
        let Some((created, text)) = raw.as_deref().and_then(parse_entry) else {
            let removed = self.remove_if(&path, |path| match read_entry(path) {
                EntryRead::Bytes(raw) => parse_entry(&raw).is_none(),
                EntryRead::Unusable => true,
                EntryRead::Missing => false,
            });
            if removed {
                log::warn!("Removed an unreadable preprocessing cache entry");
            }
            return None;
        };
        if self.expired(created) {
            self.remove_if(&path, |path| {
                read_created(path).is_some_and(|created| self.expired(created))
            });
            return None;
        }
        // Least recently used is judged by modification time.
        if let Ok(file) = fs::File::options().append(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(text)
    }

    /// Stores `text` under `key` in the current generation.
    #[cfg(test)]
    pub fn put(&self, key: &str, text: &str) {
        self.put_since(key, text, self.generation());
    }

    /// Stores `text` under `key` unless the cache was cleared since
    /// `generation` (the completion that produced it began before the
    /// clear). Best effort: a failure is logged and the read goes on.
    pub fn put_since(&self, key: &str, text: &str, generation: u64) {
        self.sweep_if_due();
        if let Err(e) = self.try_put(key, text, generation) {
            log::warn!("Could not write the preprocessing cache: {e}");
        }
    }

    fn try_put(&self, key: &str, text: &str, generation: u64) -> std::io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let Some(path) = self.entry_path(key) else {
            return Err(std::io::Error::other("invalid cache key"));
        };
        let mut approx = self.approx_bytes.lock().unwrap_or_else(|p| p.into_inner());
        if self.generation() != generation {
            log::debug!("Dropped a preprocessing result computed before the cache was cleared");
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let body = format!("{MAGIC}\n{FORMAT_VERSION}\n{}\n{text}", now_secs());
        let needed = body.len() as u64;
        if needed > MAX_ENTRY_BYTES {
            log::debug!("A preprocessing result too large to cache was not stored");
            return Ok(());
        }
        // Room first: evict down to what leaves space for this entry, and
        // skip the write when files that cannot be deleted keep the cache
        // full.
        let mut total = match *approx {
            Some(bytes) => bytes,
            None => self.scan().iter().map(|f| f.len).sum(),
        };
        if total + needed > self.max_bytes {
            let target = (self.max_bytes / 100 * EVICT_TO_PERCENT)
                .min(self.max_bytes.saturating_sub(needed));
            total = self.evict(target);
        }
        *approx = Some(total);
        if total + needed > self.max_bytes {
            log::warn!("The preprocessing cache is full and could not be trimmed: not stored");
            return Ok(());
        }
        let tmp = self.dir.join(format!(
            "{key}.{}.{}.{TMP_EXT}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let written = options
            .open(&tmp)
            .and_then(|mut file| file.write_all(body.as_bytes()))
            .and_then(|_| fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        *approx = Some(total + needed);
        Ok(())
    }

    /// Entry files in the directory (temp files and anything else skipped).
    fn scan(&self) -> Vec<EntryFile> {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        dir.filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_str()?;
                let key = name.strip_suffix(&format!(".{ENTRY_EXT}"))?;
                if !is_key(key) {
                    return None;
                }
                let meta = entry.metadata().ok()?;
                meta.is_file().then(|| EntryFile {
                    len: meta.len(),
                    modified: meta.modified().unwrap_or(UNIX_EPOCH),
                    path,
                })
            })
            .collect()
    }

    /// Deletes stale temp files, then the least recently used entries (by
    /// modification time, which a hit touches) until the cache is at most
    /// `target` bytes. Returns the bytes left. Files another process already
    /// removed are skipped. Expiry is the sweep's job.
    fn evict(&self, target: u64) -> u64 {
        self.remove_stale_temp_files();
        let mut files = self.scan();
        files.sort_by_key(|file| file.modified);
        let mut total: u64 = files.iter().map(|f| f.len).sum();
        for file in &files {
            if total <= target {
                break;
            }
            // Only what is actually gone stops counting.
            if self.remove_file(&file.path) {
                total = total.saturating_sub(file.len);
            }
        }
        total
    }

    /// Deletes temp files a write left behind (it crashed before the
    /// rename): another process's (an earlier run of the app) right away,
    /// this process's once older than [`STALE_TMP_AGE`]. Runs with every
    /// expiry sweep (at start and hourly) and before eviction.
    fn remove_stale_temp_files(&self) {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return;
        };
        let ours = format!(".{}.", std::process::id());
        for entry in dir.filter_map(Result::ok) {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(&format!(".{TMP_EXT}")) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STALE_TMP_AGE);
            if old || !name.contains(&ours) {
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// Whether the file is gone (removed now or already).
    fn remove_file(&self, path: &Path) -> bool {
        match fs::remove_file(path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                log::warn!("Could not remove a preprocessing cache entry: {e}");
                false
            }
        }
    }

    /// Current size on disk (after a sweep of expired entries, if due).
    pub fn usage(&self) -> CacheUsage {
        self.sweep_if_due();
        self.measure()
    }

    fn measure(&self) -> CacheUsage {
        let files = self.scan();
        CacheUsage {
            bytes: files.iter().map(|f| f.len).sum(),
            entries: files.len() as u64,
        }
    }

    /// Deletes every entry (and temp file). Returns the size left, which is
    /// zero unless a file could not be removed.
    /// Deletes every entry and temp file. Fails when the directory cannot
    /// be listed or a file cannot be deleted (one already gone counts as
    /// deleted).
    pub fn clear(&self) -> Result<(), ClearError> {
        let mut approx = self.approx_bytes.lock().unwrap_or_else(|p| p.into_inner());
        // Under the write lock: a completion that began before this point
        // can no longer write.
        self.generation.fetch_add(1, Ordering::SeqCst);
        *approx = None;
        let dir = match fs::read_dir(&self.dir) {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(ClearError::Unreadable(e.to_string())),
        };
        let mut left = 0u64;
        for entry in dir {
            let entry = entry.map_err(|e| ClearError::Unreadable(e.to_string()))?;
            let path = entry.path();
            let ours = path
                .extension()
                .is_some_and(|ext| ext == ENTRY_EXT || ext == TMP_EXT);
            if !ours {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("Could not remove a preprocessing cache file: {e}");
                    left += 1;
                }
            }
        }
        if left > 0 {
            return Err(ClearError::Left(left));
        }
        Ok(())
    }
}

/// The app's cache, in `<app data>/preprocess-cache`: one instance per
/// process, shared by reads and the settings commands.
pub fn shared(app: &tauri::AppHandle) -> Option<Arc<PreprocessCache>> {
    use tauri::Manager;
    static SHARED: OnceLock<Arc<PreprocessCache>> = OnceLock::new();
    if let Some(cache) = SHARED.get() {
        return Some(Arc::clone(cache));
    }
    let dir = app.path().app_data_dir().ok()?.join(CACHE_DIR_NAME);
    Some(Arc::clone(SHARED.get_or_init(|| {
        let cache = Arc::new(PreprocessCache::new(dir));
        let sweeping = Arc::clone(&cache);
        std::thread::spawn(move || sweeping.sweep_if_due());
        cache
    })))
}

/// Creation time from an entry's header, without reading the whole file.
fn read_created(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut header = Vec::with_capacity(HEADER_BYTES);
    open_regular(path)
        .ok()?
        .take(HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .ok()?;
    let header = String::from_utf8_lossy(&header);
    let mut lines = header.splitn(4, '\n');
    if lines.next()? != MAGIC || lines.next()?.parse::<u32>().ok()? != FORMAT_VERSION {
        return None;
    }
    lines.next()?.parse().ok()
}

/// What reading an entry file found.
enum EntryRead {
    Bytes(Vec<u8>),
    Missing,
    /// Not a regular file, or larger than [`MAX_ENTRY_BYTES`]: never read
    /// whole.
    Unusable,
}

/// Opens `path` only if it is a regular file, never following a symlink.
/// On Unix the open itself does not block (a FIFO swapped in at a key
/// after any check is opened without waiting for a writer) and the
/// descriptor is checked before anything is read. `Err` of kind
/// `InvalidData` when it is something else.
fn open_regular(path: &Path) -> std::io::Result<fs::File> {
    let not_regular = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a regular file");
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let file = match options.open(path) {
        Ok(file) => file,
        // A symlink at the key (O_NOFOLLOW).
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(not_regular()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

/// An entry file, read up to [`MAX_ENTRY_BYTES`].
fn read_entry(path: &Path) -> EntryRead {
    use std::io::Read;
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return EntryRead::Unusable,
        Err(_) => return EntryRead::Missing,
    };
    if file.metadata().is_ok_and(|m| m.len() > MAX_ENTRY_BYTES) {
        return EntryRead::Unusable;
    }
    let mut raw = Vec::new();
    if file
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut raw)
        .is_err()
    {
        return EntryRead::Missing;
    }
    if raw.len() as u64 > MAX_ENTRY_BYTES {
        return EntryRead::Unusable;
    }
    EntryRead::Bytes(raw)
}

/// `(created_at_secs, text)` of an entry file, `None` if it is not one of
/// this version.
fn parse_entry(raw: &[u8]) -> Option<(u64, String)> {
    let raw = std::str::from_utf8(raw).ok()?;
    let mut lines = raw.splitn(4, '\n');
    if lines.next()? != MAGIC {
        return None;
    }
    if lines.next()?.parse::<u32>().ok()? != FORMAT_VERSION {
        return None;
    }
    let created = lines.next()?.parse::<u64>().ok()?;
    let text = lines.next()?;
    if text.trim().is_empty() {
        return None;
    }
    Some((created, text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reader-preprocess-cache-{name}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn parts<'a>(prompt: &'a str, model: &'a str, endpoint: &'a str) -> KeyParts<'a> {
        KeyParts {
            system_prompt: prompt,
            model,
            endpoint,
            credential: None,
        }
    }

    const ORIGIN: &str = "http://127.0.0.1:11434/v1/chat/completions";

    #[test]
    fn key_changes_with_prompt_model_and_origin_but_not_spacing() {
        let base = cache_key("R$ 10,00 hoje.", &parts("p", "m", ORIGIN));
        assert_eq!(base.len(), 64);
        assert_eq!(
            base,
            cache_key("  R$ 10,00\n hoje. ", &parts("p", "m", ORIGIN))
        );
        assert_eq!(
            base,
            cache_key("R$ 10,00 hoje.", &parts("p", " m ", ORIGIN))
        );
        for other in [
            cache_key("R$ 10,00 amanhã.", &parts("p", "m", ORIGIN)),
            cache_key("R$ 10,00 hoje.", &parts("p2", "m", ORIGIN)),
            cache_key("R$ 10,00 hoje.", &parts("p", "m2", ORIGIN)),
            cache_key(
                "R$ 10,00 hoje.",
                &parts("p", "m", "https://llm.example.com:443"),
            ),
        ] {
            assert_ne!(base, other);
        }
        // Fields cannot bleed into each other.
        assert_ne!(
            cache_key("t", &parts("ab", "c", ORIGIN)),
            cache_key("t", &parts("a", "bc", ORIGIN))
        );
    }

    #[test]
    fn hit_after_put_and_miss_otherwise() {
        let dir = temp_dir("hit");
        let cache = PreprocessCache::new(dir.clone());
        let key = cache_key("1º lugar", &parts("p", "m", ORIGIN));
        assert_eq!(cache.get(&key), None);
        cache.put(&key, "primeiro lugar");
        assert_eq!(cache.get(&key).as_deref(), Some("primeiro lugar"));
        let other = cache_key("1º lugar", &parts("p", "outro", ORIGIN));
        assert_eq!(cache.get(&other), None);
        assert_eq!(cache.usage().entries, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_with_newlines_round_trips() {
        let dir = temp_dir("newlines");
        let cache = PreprocessCache::new(dir.clone());
        let key = cache_key("a", &parts("p", "m", ORIGIN));
        cache.put(&key, "linha um.\nlinha dois.\n\nfim.");
        assert_eq!(
            cache.get(&key).as_deref(),
            Some("linha um.\nlinha dois.\n\nfim.")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_entries_are_misses_and_removed() {
        let dir = temp_dir("expiry");
        let cache = PreprocessCache::with_limits(dir.clone(), DEFAULT_MAX_BYTES, DEFAULT_MAX_AGE);
        let key = cache_key("velho", &parts("p", "m", ORIGIN));
        cache.put(&key, "velho");
        // Rewrite the entry as created 31 days ago.
        let path = cache.entry_path(&key).unwrap();
        let old = now_secs() - 31 * 24 * 60 * 60;
        fs::write(&path, format!("{MAGIC}\n{FORMAT_VERSION}\n{old}\nvelho")).unwrap();
        assert_eq!(cache.get(&key), None);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_entries_are_swept_even_when_never_read_and_under_the_limit() {
        let dir = temp_dir("sweep");
        let cache = PreprocessCache::new(dir.clone());
        let old_key = cache_key("velho", &parts("p", "m", ORIGIN));
        let new_key = cache_key("novo", &parts("p", "m", ORIGIN));
        cache.put(&old_key, "velho");
        let old_path = cache.entry_path(&old_key).unwrap();
        let old = now_secs() - 31 * 24 * 60 * 60;
        fs::write(
            &old_path,
            format!("{MAGIC}\n{FORMAT_VERSION}\n{old}\nvelho"),
        )
        .unwrap();
        // Recently used (mtime now), but created 31 days ago.
        // A fresh instance (an app start) sweeps on first use.
        let reopened = PreprocessCache::new(dir.clone());
        reopened.put(&new_key, "novo");
        assert!(!old_path.exists(), "expired entry swept");
        assert!(reopened.entry_path(&new_key).unwrap().exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// An expired entry is rewritten while it is being removed (the
    /// rewrite starts between the inspection and the deletion): the
    /// rewrite survives.
    fn rewrite_during_removal(name: &str, remove: impl FnOnce(&PreprocessCache, &str)) {
        let dir = temp_dir(name);
        let cache = std::sync::Arc::new(PreprocessCache::new(dir.clone()));
        let key = cache_key("velho", &parts("p", "m", ORIGIN));
        cache.put(&key, "velho");
        let path = cache.entry_path(&key).unwrap();
        let old = now_secs() - 31 * 24 * 60 * 60;
        fs::write(&path, format!("{MAGIC}\n{FORMAT_VERSION}\n{old}\nvelho")).unwrap();
        let writer: std::sync::Arc<Mutex<Option<std::thread::JoinHandle<()>>>> =
            std::sync::Arc::default();
        {
            let weak = std::sync::Arc::downgrade(&cache);
            let writer = std::sync::Arc::clone(&writer);
            let key = key.clone();
            *cache.before_remove.lock().unwrap() = Some(Box::new(move || {
                let cache = weak.upgrade().unwrap();
                let key = key.clone();
                *writer.lock().unwrap() = Some(std::thread::spawn(move || {
                    cache.put(&key, "novo");
                }));
                // Time for the rewrite to land, if nothing holds it off.
                std::thread::sleep(Duration::from_millis(100));
            }));
        }
        remove(&cache, &key);
        writer.lock().unwrap().take().unwrap().join().unwrap();
        *cache.before_remove.lock().unwrap() = None;
        assert_eq!(cache.get(&key).as_deref(), Some("novo"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sweep_never_deletes_a_rewrite_made_after_it_looked() {
        rewrite_during_removal("sweep-race", |cache, _| cache.sweep_expired());
    }

    #[test]
    fn a_read_never_deletes_a_rewrite_made_after_it_looked() {
        rewrite_during_removal("get-race", |cache, key| {
            assert_eq!(cache.get(key), None);
        });
    }

    #[test]
    fn temp_files_left_by_a_crash_are_removed_at_start_and_by_sweeps() {
        let dir = temp_dir("tmp-sweep");
        fs::create_dir_all(&dir).unwrap();
        let key = cache_key("texto", &parts("p", "m", ORIGIN));
        // A crashed earlier run, a minute ago: well under the cache limit.
        let earlier_run = dir.join(format!("{key}.1.0.{TMP_EXT}"));
        fs::write(&earlier_run, "texto reescrito").unwrap();
        // A write of this process in flight.
        let in_flight = dir.join(format!("{key}.{}.9.{TMP_EXT}", std::process::id()));
        fs::write(&in_flight, "em andamento").unwrap();
        // This process's, but older than an hour.
        let old_ours = dir.join(format!("{key}.{}.8.{TMP_EXT}", std::process::id()));
        fs::write(&old_ours, "velho").unwrap();
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        fs::File::options()
            .append(true)
            .open(&old_ours)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();

        // App start: the first use sweeps.
        let cache = PreprocessCache::new(dir.clone());
        cache.sweep_if_due();
        assert!(!earlier_run.exists());
        assert!(!old_ours.exists());
        assert!(in_flight.exists());

        // An hourly sweep catches it once it is old.
        fs::File::options()
            .append(true)
            .open(&in_flight)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        cache.sweep_expired();
        assert!(!in_flight.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_symlink_at_a_key_is_opened_without_waiting_and_refused() {
        let dir = temp_dir("open-regular");
        fs::create_dir_all(&dir).unwrap();
        // A FIFO with no writer: a plain open would block here, whatever
        // was checked before it.
        let fifo = dir.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success());
        assert!(made);
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(open_regular(&path).map(|_| ()).map_err(|e| e.kind()));
        });
        let opened = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the open waited for a writer");
        assert_eq!(opened, Err(std::io::ErrorKind::InvalidData));
        // A symlink to a regular file is not followed.
        let target = dir.join("target");
        fs::write(&target, "x").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            open_regular(&link).map(|_| ()).map_err(|e| e.kind()),
            Err(std::io::ErrorKind::InvalidData)
        );
        assert!(open_regular(&target).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_and_irregular_files_at_a_key_are_never_read_whole() {
        let dir = temp_dir("irregular");
        let cache = PreprocessCache::new(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        // A valid header, then far more than an entry can hold.
        let big = cache_key("grande", &parts("p", "m", ORIGIN));
        let big_path = cache.entry_path(&big).unwrap();
        let mut body = format!("{MAGIC}\n{FORMAT_VERSION}\n{}\n", now_secs()).into_bytes();
        body.resize(4 * 1024 * 1024, b'a');
        fs::write(&big_path, body).unwrap();
        assert_eq!(cache.get(&big), None);
        assert!(!big_path.exists(), "an oversized file is removed");
        // A FIFO never makes the lookup wait for a writer.
        let fifo = cache_key("fila", &parts("p", "m", ORIGIN));
        let fifo_path = cache.entry_path(&fifo).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .is_ok_and(|s| s.success());
        if made {
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = PreprocessCache::new(dir.clone());
            let key = fifo.clone();
            std::thread::spawn(move || {
                let _ = tx.send(reader.get(&key));
            });
            let got = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("the lookup hung on a FIFO");
            assert_eq!(got, None);
        }
        // Results too large to cache are not stored.
        let huge = cache_key("enorme", &parts("p", "m", ORIGIN));
        cache.put(&huge, &"b".repeat(512 * 1024));
        assert!(!cache.entry_path(&huge).unwrap().exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_that_began_before_a_clear_is_dropped() {
        let dir = temp_dir("generation");
        let cache = PreprocessCache::new(dir.clone());
        let key = cache_key("texto", &parts("p", "m", ORIGIN));
        let started = cache.generation();
        cache.clear().unwrap();
        cache.put_since(&key, "reescrito", started);
        assert_eq!(cache.get(&key), None);
        cache.put_since(&key, "reescrito", cache.generation());
        assert_eq!(cache.get(&key).as_deref(), Some("reescrito"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn clear_reports_what_it_could_not_delete() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("partial");
        let cache = PreprocessCache::new(dir.clone());
        cache.put(&cache_key("a", &parts("p", "m", ORIGIN)), "a");
        // A temp file holding a rewrite counts too.
        fs::write(dir.join(format!("{}.1.1.{TMP_EXT}", "a".repeat(64))), "x").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let result = cache.clear();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(result, Err(ClearError::Left(2)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn clear_fails_when_the_directory_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("unlistable");
        let cache = PreprocessCache::new(dir.clone());
        cache.put(&cache_key("a", &parts("p", "m", ORIGIN)), "a");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        let result = cache.clear();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            matches!(result, Err(ClearError::Unreadable(_))),
            "{result:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_a_cache_never_written_succeeds() {
        let dir = temp_dir("never");
        assert_eq!(PreprocessCache::new(dir).clear(), Ok(()));
    }

    #[test]
    fn corrupted_entries_are_misses_and_removed() {
        let dir = temp_dir("corrupt");
        let cache = PreprocessCache::new(dir.clone());
        for (i, garbage) in [
            b"".to_vec(),
            b"not a cache entry".to_vec(),
            format!("{MAGIC}\n999\n1\ntexto").into_bytes(),
            format!("{MAGIC}\n{FORMAT_VERSION}\nnot-a-time\ntexto").into_bytes(),
            format!("{MAGIC}\n{FORMAT_VERSION}\n{}\n   ", now_secs()).into_bytes(),
            vec![0xff, 0xfe, 0x00, 0x01],
        ]
        .into_iter()
        .enumerate()
        {
            let key = cache_key(&format!("t{i}"), &parts("p", "m", ORIGIN));
            let path = cache.entry_path(&key).unwrap();
            fs::create_dir_all(&dir).unwrap();
            fs::write(&path, garbage).unwrap();
            assert_eq!(cache.get(&key), None, "case {i}");
            assert!(!path.exists(), "case {i}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn least_recently_used_entries_are_evicted_past_the_limit() {
        let dir = temp_dir("lru");
        let text = "x".repeat(1000);
        // Room for about four entries.
        let cache = PreprocessCache::with_limits(dir.clone(), 4500, DEFAULT_MAX_AGE);
        let keys: Vec<String> = (0..4)
            .map(|i| cache_key(&format!("t{i}"), &parts("p", "m", ORIGIN)))
            .collect();
        let base = SystemTime::now() - Duration::from_secs(100);
        for (i, key) in keys.iter().enumerate() {
            cache.put(key, &text);
            // Distinct, increasing modification times.
            let file = fs::File::options()
                .append(true)
                .open(cache.entry_path(key).unwrap())
                .unwrap();
            file.set_modified(base + Duration::from_secs(i as u64 * 10))
                .unwrap();
        }
        // Using entry 0 makes entry 1 the least recently used.
        assert!(cache.get(&keys[0]).is_some());
        let fifth = cache_key("t4", &parts("p", "m", ORIGIN));
        cache.put(&fifth, &text);
        assert!(cache.usage().bytes <= 4500);
        assert!(cache.get(&keys[1]).is_none(), "LRU entry evicted");
        assert!(cache.get(&keys[0]).is_some(), "recently used entry kept");
        assert!(cache.get(&fifth).is_some(), "new entry kept");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Entries that cannot be deleted (macOS user-immutable flag) fill the
    /// cache: eviction cannot make room, so a new entry is not written and
    /// the size estimate stays honest.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_is_skipped_when_eviction_cannot_make_room() {
        let dir = temp_dir("locked");
        let text = "x".repeat(1000);
        let cache = PreprocessCache::with_limits(dir.clone(), 4500, DEFAULT_MAX_AGE);
        let keys: Vec<String> = (0..4)
            .map(|i| cache_key(&format!("t{i}"), &parts("p", "m", ORIGIN)))
            .collect();
        for key in &keys {
            cache.put(key, &text);
        }
        let paths: Vec<PathBuf> = keys.iter().map(|k| cache.entry_path(k).unwrap()).collect();
        let flag = |value: &str| {
            for path in &paths {
                assert!(std::process::Command::new("chflags")
                    .arg(value)
                    .arg(path)
                    .status()
                    .unwrap()
                    .success());
            }
        };
        flag("uchg");
        let fifth = cache_key("t4", &parts("p", "m", ORIGIN));
        cache.put(&fifth, &text);
        let sixth = cache_key("t5", &parts("p", "m", ORIGIN));
        cache.put(&sixth, &text);
        let usage = cache.usage();
        flag("nouchg");
        assert!(
            !cache.entry_path(&fifth).unwrap().exists(),
            "no room: not written"
        );
        assert!(!cache.entry_path(&sixth).unwrap().exists());
        assert!(usage.bytes <= 4500, "{usage:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_removes_everything() {
        let dir = temp_dir("clear");
        let cache = PreprocessCache::new(dir.clone());
        for i in 0..3 {
            cache.put(
                &cache_key(&format!("t{i}"), &parts("p", "m", ORIGIN)),
                "texto",
            );
        }
        assert_eq!(cache.usage().entries, 3);
        assert_eq!(cache.clear(), Ok(()));
        assert_eq!(cache.usage(), CacheUsage::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_writers_and_readers_never_see_half_an_entry() {
        let dir = temp_dir("concurrent");
        let cache = std::sync::Arc::new(PreprocessCache::new(dir.clone()));
        let key = cache_key("mesmo", &parts("p", "m", ORIGIN));
        let texts: Vec<String> = (0..4).map(|i| format!("versão {i} ").repeat(200)).collect();
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let cache = std::sync::Arc::clone(&cache);
                let key = key.clone();
                let texts = texts.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        if t % 2 == 0 {
                            cache.put(&key, &texts[(t + i) % texts.len()]);
                        } else if let Some(text) = cache.get(&key) {
                            assert!(texts.contains(&text), "torn read");
                        }
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(texts.contains(&cache.get(&key).unwrap()));
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == TMP_EXT)
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_that_are_not_hashes_are_refused() {
        let dir = temp_dir("badkey");
        let cache = PreprocessCache::new(dir.clone());
        cache.put("../escape", "x");
        assert_eq!(cache.get("../escape"), None);
        assert!(!dir.join("../escape.entry").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
