use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use log::{debug, error, info, warn};
use rusqlite::{params, Connection, OptionalExtension};
use rusqlite_migration::{Migrations, M};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};

/// Name of the WAV file of a new entry: the second it was saved in (kept
/// for display and sorting) plus the sub-second time and a per-process
/// counter, so two entries saved in the same second never share a file.
fn history_file_name(now: DateTime<Utc>) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "fazer-ai-reader-{}-{:09}-{}.wav",
        now.timestamp(),
        now.timestamp_subsec_nanos(),
        seq
    )
}

const AUDIO_DIR_NAME: &str = "audio";
/// Where a read's audio is written while it plays, outside the directory
/// the webview may read; moved to `audio/` when the read finishes.
const PARTIAL_DIR_NAME: &str = "history-partial";
/// Files of reads in progress are never swept; anything else in the
/// partial directory was left by a crash. Swept at startup (single
/// instance: nothing is in progress) and at most this often after.
const SPOOL_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Paths of the spools of reads in progress.
pub type ActiveSpools = std::sync::Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>;

/// Deletes the files in `dir` that are not spools in progress.
pub fn remove_orphan_spools(dir: &Path, active: &ActiveSpools) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let active = active.lock().unwrap_or_else(|p| p.into_inner());
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_file() && !active.contains(&path) {
            match fs::remove_file(&path) {
                Ok(()) => info!("Removed a history file left by an interrupted read"),
                Err(e) => warn!("Could not remove a leftover history file: {}", e),
            }
        }
    }
}
const LEGACY_RECORDINGS_DIR_NAME: &str = "recordings";

/// Database migrations for transcription history.
/// Each migration is applied in order. The library tracks which migrations
/// have been applied using SQLite's user_version pragma.
///
/// Note: For users upgrading from tauri-plugin-sql, migrate_from_tauri_plugin_sql()
/// converts the old _sqlx_migrations table tracking to the user_version pragma,
/// ensuring migrations don't re-run on existing databases.
static MIGRATIONS: &[M] = &[M::up(
    "CREATE TABLE IF NOT EXISTS transcription_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_name TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            saved BOOLEAN NOT NULL DEFAULT 0,
            title TEXT NOT NULL,
            transcription_text TEXT NOT NULL
        );",
)];

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct HistoryEntry {
    pub id: i64,
    pub file_name: String,
    pub timestamp: i64,
    pub saved: bool,
    pub title: String,
    pub transcription_text: String,
}

pub struct HistoryManager {
    app_handle: AppHandle,
    audio_dir: PathBuf,
    partial_dir: PathBuf,
    db_path: PathBuf,
    active_spools: ActiveSpools,
    last_spool_sweep: std::sync::Mutex<std::time::Instant>,
}

/// A read's audio, written to a WAV file as it is played, so a long read
/// never holds its whole audio in memory. Dropped without
/// [`HistoryManager::save_spooled`], the file is deleted.
pub struct HistorySpool {
    writer: Option<hound::WavWriter<BufWriter<fs::File>>>,
    path: PathBuf,
    samples: u64,
    active: Option<ActiveSpools>,
}

impl HistorySpool {
    /// A new 16-bit mono WAV file in `dir`, with a name unique to this read,
    /// listed in `active` (so sweeps skip it) until finished or dropped.
    pub fn create(dir: &Path, sample_rate: u32, active: Option<ActiveSpools>) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(dir)?;
        let path = dir.join(format!(
            "read-{}-{}-{}.wav",
            std::process::id(),
            Utc::now().timestamp_millis(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        if let Some(active) = &active {
            active
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(path.clone());
        }
        let writer = match hound::WavWriter::create(&path, spec) {
            Ok(writer) => writer,
            Err(e) => {
                if let Some(active) = &active {
                    active
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&path);
                }
                return Err(e.into());
            }
        };
        Ok(Self {
            writer: Some(writer),
            path,
            samples: 0,
            active,
        })
    }

    fn untrack(&self, path: &Path) {
        if let Some(active) = &self.active {
            active
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(path);
        }
    }

    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        let Some(writer) = self.writer.as_mut() else {
            return Ok(());
        };
        for sample in samples {
            writer.write_sample((sample * i16::MAX as f32) as i16)?;
        }
        self.samples += samples.len() as u64;
        Ok(())
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// Completes the WAV file and returns its path.
    /// The file stays listed as active: the caller moves it right away.
    pub(crate) fn finish(mut self) -> Result<(PathBuf, Option<ActiveSpools>)> {
        if let Some(writer) = self.writer.take() {
            writer.finalize()?;
        }
        Ok((std::mem::take(&mut self.path), self.active.take()))
    }
}

impl Drop for HistorySpool {
    fn drop(&mut self) {
        if self.writer.take().is_some() || !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
            self.untrack(&self.path);
        }
    }
}

impl HistoryManager {
    pub fn new(app_handle: &AppHandle) -> Result<Self> {
        // Use "audio" as the storage directory.
        // If this is an upgraded install, rename legacy "recordings" once.
        let app_data_dir = app_handle.path().app_data_dir()?;
        let audio_dir = app_data_dir.join(AUDIO_DIR_NAME);
        let legacy_recordings_dir = app_data_dir.join(LEGACY_RECORDINGS_DIR_NAME);
        let db_path = app_data_dir.join("history.db");

        if !audio_dir.exists() && legacy_recordings_dir.exists() {
            match fs::rename(&legacy_recordings_dir, &audio_dir) {
                Ok(_) => info!(
                    "Migrated legacy '{}' directory to '{}'",
                    LEGACY_RECORDINGS_DIR_NAME, AUDIO_DIR_NAME
                ),
                Err(err) => warn!(
                    "Legacy '{}' directory rename to '{}' failed: {}",
                    LEGACY_RECORDINGS_DIR_NAME, AUDIO_DIR_NAME, err
                ),
            }
        }

        if !audio_dir.exists() {
            fs::create_dir_all(&audio_dir)?;
            debug!("Created audio directory: {:?}", audio_dir);
        }

        let manager = Self {
            app_handle: app_handle.clone(),
            audio_dir,
            partial_dir: app_data_dir.join(PARTIAL_DIR_NAME),
            db_path,
            active_spools: ActiveSpools::default(),
            last_spool_sweep: std::sync::Mutex::new(std::time::Instant::now()),
        };
        // Single instance: no read is in progress yet.
        remove_orphan_spools(&manager.partial_dir, &manager.active_spools);

        // Initialize database and run migrations synchronously
        manager.init_database()?;

        Ok(manager)
    }

    fn init_database(&self) -> Result<()> {
        info!("Initializing database at {:?}", self.db_path);

        let mut conn = Connection::open(&self.db_path)?;

        // Handle migration from tauri-plugin-sql to rusqlite_migration
        // tauri-plugin-sql used _sqlx_migrations table, rusqlite_migration uses user_version pragma
        self.migrate_from_tauri_plugin_sql(&conn)?;

        // Create migrations object and run to latest version
        let migrations = Migrations::new(MIGRATIONS.to_vec());

        // Validate migrations in debug builds
        #[cfg(debug_assertions)]
        migrations.validate().expect("Invalid migrations");

        // Get current version before migration
        let version_before: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        debug!("Database version before migration: {}", version_before);

        // Apply any pending migrations
        migrations.to_latest(&mut conn)?;

        // Get version after migration
        let version_after: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version_after > version_before {
            info!(
                "Database migrated from version {} to {}",
                version_before, version_after
            );
        } else {
            debug!("Database already at latest version {}", version_after);
        }

        Ok(())
    }

    /// Migrate from tauri-plugin-sql's migration tracking to rusqlite_migration's.
    /// tauri-plugin-sql used a _sqlx_migrations table, while rusqlite_migration uses
    /// SQLite's user_version pragma. This function checks if the old system was in use
    /// and sets the user_version accordingly so migrations don't re-run.
    fn migrate_from_tauri_plugin_sql(&self, conn: &Connection) -> Result<()> {
        // Check if the old _sqlx_migrations table exists
        let has_sqlx_migrations: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);

        if !has_sqlx_migrations {
            return Ok(());
        }

        // Check current user_version
        let current_version: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if current_version > 0 {
            // Already migrated to rusqlite_migration system
            return Ok(());
        }

        // Get the highest version from the old migrations table
        let old_version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if old_version > 0 {
            info!(
                "Migrating from tauri-plugin-sql (version {}) to rusqlite_migration",
                old_version
            );

            // Set user_version to match the old migration state
            conn.pragma_update(None, "user_version", old_version)?;

            // Optionally drop the old migrations table (keeping it doesn't hurt)
            // conn.execute("DROP TABLE IF EXISTS _sqlx_migrations", [])?;

            info!(
                "Migration tracking converted: user_version set to {}",
                old_version
            );
        }

        Ok(())
    }

    fn get_connection(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    /// Starts writing a read's audio to disk (see [`HistorySpool`]).
    pub fn begin_spool(&self, sample_rate: u32) -> Result<HistorySpool> {
        let due = {
            let mut last = self
                .last_spool_sweep
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let due = last.elapsed() >= SPOOL_SWEEP_INTERVAL;
            if due {
                *last = std::time::Instant::now();
            }
            due
        };
        if due {
            remove_orphan_spools(&self.partial_dir, &self.active_spools);
        }
        HistorySpool::create(
            &self.partial_dir,
            sample_rate,
            Some(std::sync::Arc::clone(&self.active_spools)),
        )
    }

    /// Completes a spooled read and adds it to the history: the WAV moves
    /// to the audio directory and gets its database row.
    pub fn save_spooled(&self, spool: HistorySpool, transcription_text: String) -> Result<()> {
        let (partial, active) = spool.finish()?;
        let untrack = |path: &Path| {
            if let Some(active) = &active {
                active
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(path);
            }
        };
        let now = Utc::now();
        let timestamp = now.timestamp();
        let file_name = history_file_name(now);
        let title = self.format_timestamp_title(timestamp);
        if !self.audio_dir.exists() {
            fs::create_dir_all(&self.audio_dir)?;
        }
        let file_path = self.audio_dir.join(&file_name);
        let moved = fs::rename(&partial, &file_path);
        if moved.is_err() {
            let _ = fs::remove_file(&partial);
        }
        untrack(&partial);
        moved?;
        self.save_to_database(file_name, timestamp, title, transcription_text)?;
        self.cleanup_old_entries()?;
        if let Err(e) = self.app_handle.emit("history-updated", ()) {
            error!("Failed to emit history-updated event: {}", e);
        }
        Ok(())
    }

    fn save_to_database(
        &self,
        file_name: String,
        timestamp: i64,
        title: String,
        transcription_text: String,
    ) -> Result<()> {
        let conn = self.get_connection()?;
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![file_name, timestamp, false, title, transcription_text],
        )?;

        debug!("Saved transcription to database");
        Ok(())
    }

    pub fn cleanup_old_entries(&self) -> Result<()> {
        let retention_period = crate::settings::get_history_retention_period(&self.app_handle);

        match retention_period {
            crate::settings::HistoryRetentionPeriod::Never => {
                // Don't delete anything
                Ok(())
            }
            crate::settings::HistoryRetentionPeriod::PreserveLimit => {
                // Use the old count-based logic with history_limit
                let limit = crate::settings::get_history_limit(&self.app_handle);
                self.cleanup_by_count(limit)
            }
            _ => {
                // Use time-based logic
                self.cleanup_by_time(retention_period)
            }
        }
    }

    fn delete_entries_and_files(&self, entries: &[(i64, String)]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }

        let conn = self.get_connection()?;
        let mut deleted_count = 0;

        for (id, file_name) in entries {
            // Delete database entry
            conn.execute(
                "DELETE FROM transcription_history WHERE id = ?1",
                params![id],
            )?;

            // Delete WAV file
            let file_path = self.get_audio_file_path(file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete WAV file {}: {}", file_name, e);
                } else {
                    debug!("Deleted old WAV file: {}", file_name);
                    deleted_count += 1;
                }
            }
        }

        Ok(deleted_count)
    }

    fn cleanup_by_count(&self, limit: usize) -> Result<()> {
        let conn = self.get_connection()?;

        // Get all entries that are not saved, ordered by timestamp desc
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history WHERE saved = 0 ORDER BY timestamp DESC"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        if entries.len() > limit {
            let entries_to_delete = &entries[limit..];
            let deleted_count = self.delete_entries_and_files(entries_to_delete)?;

            if deleted_count > 0 {
                debug!("Cleaned up {} old history entries by count", deleted_count);
            }
        }

        Ok(())
    }

    fn cleanup_by_time(
        &self,
        retention_period: crate::settings::HistoryRetentionPeriod,
    ) -> Result<()> {
        let conn = self.get_connection()?;

        // Calculate cutoff timestamp (current time minus retention period)
        let now = Utc::now().timestamp();
        let cutoff_timestamp = match retention_period {
            crate::settings::HistoryRetentionPeriod::Days3 => now - (3 * 24 * 60 * 60), // 3 days in seconds
            crate::settings::HistoryRetentionPeriod::Weeks2 => now - (2 * 7 * 24 * 60 * 60), // 2 weeks in seconds
            crate::settings::HistoryRetentionPeriod::Months3 => now - (3 * 30 * 24 * 60 * 60), // 3 months in seconds (approximate)
            _ => unreachable!("Should not reach here"),
        };

        // Get all unsaved entries older than the cutoff timestamp
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history WHERE saved = 0 AND timestamp < ?1",
        )?;

        let rows = stmt.query_map(params![cutoff_timestamp], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries_to_delete: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries_to_delete.push(row?);
        }

        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!(
                "Cleaned up {} old history entries based on retention period",
                deleted_count
            );
        }

        Ok(())
    }

    pub async fn get_history_entries(&self) -> Result<Vec<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text FROM transcription_history ORDER BY timestamp DESC"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(HistoryEntry {
                id: row.get("id")?,
                file_name: row.get("file_name")?,
                timestamp: row.get("timestamp")?,
                saved: row.get("saved")?,
                title: row.get("title")?,
                transcription_text: row.get("transcription_text")?,
            })
        })?;

        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        Ok(entries)
    }

    pub fn get_latest_entry(&self) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        Self::get_latest_entry_with_conn(&conn)
    }

    fn get_latest_entry_with_conn(conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text
             FROM transcription_history
             ORDER BY timestamp DESC
             LIMIT 1",
        )?;

        let entry = stmt
            .query_row([], |row| {
                Ok(HistoryEntry {
                    id: row.get("id")?,
                    file_name: row.get("file_name")?,
                    timestamp: row.get("timestamp")?,
                    saved: row.get("saved")?,
                    title: row.get("title")?,
                    transcription_text: row.get("transcription_text")?,
                })
            })
            .optional()?;

        Ok(entry)
    }

    pub async fn toggle_saved_status(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        // Get current saved status
        let current_saved: bool = conn.query_row(
            "SELECT saved FROM transcription_history WHERE id = ?1",
            params![id],
            |row| row.get("saved"),
        )?;

        let new_saved = !current_saved;

        conn.execute(
            "UPDATE transcription_history SET saved = ?1 WHERE id = ?2",
            params![new_saved, id],
        )?;

        debug!("Toggled saved status for entry {}: {}", id, new_saved);

        // Emit history updated event
        if let Err(e) = self.app_handle.emit("history-updated", ()) {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(())
    }

    pub fn get_audio_file_path(&self, file_name: &str) -> PathBuf {
        self.audio_dir.join(file_name)
    }

    pub fn get_audio_dir_path(&self) -> PathBuf {
        self.audio_dir.clone()
    }

    pub async fn get_entry_by_id(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text
             FROM transcription_history WHERE id = ?1",
        )?;

        let entry = stmt
            .query_row([id], |row| {
                Ok(HistoryEntry {
                    id: row.get("id")?,
                    file_name: row.get("file_name")?,
                    timestamp: row.get("timestamp")?,
                    saved: row.get("saved")?,
                    title: row.get("title")?,
                    transcription_text: row.get("transcription_text")?,
                })
            })
            .optional()?;

        Ok(entry)
    }

    pub async fn delete_entry(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        // Get the entry to find the file name
        if let Some(entry) = self.get_entry_by_id(id).await? {
            // Delete the audio file first
            let file_path = self.get_audio_file_path(&entry.file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete audio file {}: {}", entry.file_name, e);
                    // Continue with database deletion even if file deletion fails
                }
            }
        }

        // Delete from database
        conn.execute(
            "DELETE FROM transcription_history WHERE id = ?1",
            params![id],
        )?;

        debug!("Deleted history entry with id: {}", id);

        // Emit history updated event
        if let Err(e) = self.app_handle.emit("history-updated", ()) {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(())
    }

    fn format_timestamp_title(&self, timestamp: i64) -> String {
        if let Some(utc_datetime) = DateTime::from_timestamp(timestamp, 0) {
            // Convert UTC to local timezone
            let local_datetime = utc_datetime.with_timezone(&Local);
            local_datetime.format("%B %e, %Y - %l:%M%p").to_string()
        } else {
            format!("Recording {}", timestamp)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn entries_saved_in_the_same_instant_get_their_own_files() {
        let now = chrono::Utc::now();
        let first = super::history_file_name(now);
        let second = super::history_file_name(now);
        assert_ne!(first, second);
        for name in [&first, &second] {
            assert!(
                name.starts_with(&format!("fazer-ai-reader-{}-", now.timestamp())),
                "{name}"
            );
            assert!(name.ends_with(".wav"), "{name}");
        }
    }

    use super::*;
    use rusqlite::{params, Connection};

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch(
            "CREATE TABLE transcription_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                saved BOOLEAN NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                transcription_text TEXT NOT NULL
            );",
        )
        .expect("create transcription_history table");
        conn
    }

    fn insert_entry(conn: &Connection, timestamp: i64, text: &str) {
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                format!("reader-{}.wav", timestamp),
                timestamp,
                false,
                format!("Recording {}", timestamp),
                text,
            ],
        )
        .expect("insert history entry");
    }

    fn spool_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "reader-spool-{name}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn spool_writes_pieces_into_one_wav() {
        let dir = spool_dir("write");
        let mut spool = HistorySpool::create(&dir, 24_000, None).unwrap();
        spool.write(&[0.5, -0.5]).unwrap();
        spool.write(&[1.0]).unwrap();
        assert_eq!(spool.samples(), 3);
        let (path, _) = spool.finish().unwrap();
        let mut reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.spec().sample_rate, 24_000);
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(samples, vec![16383, -16383, i16::MAX]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unfinished_spool_leaves_no_file() {
        let dir = spool_dir("drop");
        let active = ActiveSpools::default();
        let mut spool = HistorySpool::create(&dir, 24_000, Some(active.clone())).unwrap();
        spool.write(&[0.1; 100]).unwrap();
        let path = spool.path.clone();
        assert!(path.exists());
        assert!(active.lock().unwrap().contains(&path));
        drop(spool);
        assert!(!path.exists());
        assert!(active.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn orphan_spools_are_swept_but_reads_in_progress_are_kept() {
        let dir = spool_dir("orphans");
        let active = ActiveSpools::default();
        let spool = HistorySpool::create(&dir, 24_000, Some(active.clone())).unwrap();
        // Left by a crash, minutes ago.
        let orphan = dir.join("read-1-1-0.wav");
        fs::write(&orphan, b"RIFF").unwrap();
        remove_orphan_spools(&dir, &active);
        assert!(!orphan.exists(), "orphan removed");
        assert!(spool.path.exists(), "read in progress kept");
        drop(spool);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_latest_entry_returns_none_when_empty() {
        let conn = setup_conn();
        let entry = HistoryManager::get_latest_entry_with_conn(&conn).expect("fetch latest entry");
        assert!(entry.is_none());
    }

    #[test]
    fn get_latest_entry_returns_newest_entry() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "first");
        insert_entry(&conn, 200, "second");

        let entry = HistoryManager::get_latest_entry_with_conn(&conn)
            .expect("fetch latest entry")
            .expect("entry exists");

        assert_eq!(entry.timestamp, 200);
        assert_eq!(entry.transcription_text, "second");
    }
}
