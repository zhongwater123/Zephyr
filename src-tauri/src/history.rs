use chrono::Local;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

const DATABASE_BUSY_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("无法创建历史记录目录: {0}")]
    CreateDir(String),
    #[error("无法打开历史记录数据库: {0}")]
    Open(String),
    #[error("无法写入历史记录: {0}")]
    Database(String),
    #[error("历史记录不存在")]
    NotFound,
}

#[derive(Debug, Clone, Default)]
pub struct AppContext {
    pub app_name: Option<String>,
    pub app_title: Option<String>,
}

pub const HISTORY_ORIGIN_ASR_DIRECT: &str = "asr_direct";
pub const HISTORY_ORIGIN_ASR_FALLBACK: &str = "asr_fallback";
pub const HISTORY_ORIGIN_SMART_PROCESSED: &str = "smart_processed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryProvenance {
    pub text_origin: String,
    pub processor_profile: Option<String>,
    pub processor_version: Option<String>,
    pub learning_eligible: bool,
}

impl Default for HistoryProvenance {
    fn default() -> Self {
        Self::asr_direct()
    }
}

impl HistoryProvenance {
    pub fn asr_direct() -> Self {
        Self {
            text_origin: HISTORY_ORIGIN_ASR_DIRECT.to_string(),
            processor_profile: None,
            processor_version: None,
            learning_eligible: true,
        }
    }

    pub fn asr_fallback() -> Self {
        Self {
            text_origin: HISTORY_ORIGIN_ASR_FALLBACK.to_string(),
            processor_profile: None,
            processor_version: None,
            learning_eligible: true,
        }
    }

    pub fn smart_processed(profile: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            text_origin: HISTORY_ORIGIN_SMART_PROCESSED.to_string(),
            processor_profile: Some(profile.into()),
            processor_version: Some(version.into()),
            learning_eligible: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryItem {
    pub id: String,
    pub text: String,
    pub created_at: String,
    pub app_name: Option<String>,
    pub app_title: Option<String>,
    pub char_count: i64,
    pub text_origin: String,
    pub processor_profile: Option<String>,
    pub processor_version: Option<String>,
    pub learning_eligible: bool,
}

pub fn history_path() -> Result<PathBuf, HistoryError> {
    let dir = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("gy-typing");
    std::fs::create_dir_all(&dir).map_err(|error| HistoryError::CreateDir(error.to_string()))?;
    Ok(dir.join("history.db"))
}

// One lazy connection for the serialized delivery path. UI queries and the
// hotword agent still use independent connections and never take this lock.
#[derive(Debug, Default)]
pub struct HistoryWriter {
    connection: std::sync::Mutex<Option<(PathBuf, Connection)>>,
}

impl HistoryWriter {
    pub fn insert(
        &self,
        text: &str,
        context: &AppContext,
        provenance: &HistoryProvenance,
    ) -> Result<(), HistoryError> {
        self.insert_at(&history_path()?, text, context, provenance)
    }

    fn insert_at(
        &self,
        path: &Path,
        text: &str,
        context: &AppContext,
        provenance: &HistoryProvenance,
    ) -> Result<(), HistoryError> {
        let mut slot = self
            .connection
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (db_path, connection) = match slot.take() {
            Some(cached) if cached.0 == path => cached,
            _ => {
                let db = open_database(path)?;
                // The writer touches only the inserted row and its indexes.
                db.execute_batch("PRAGMA cache_size=-128;")
                    .map_err(|error| HistoryError::Database(error.to_string()))?;
                (path.to_owned(), db)
            }
        };
        // Only retain a healthy connection. On failure reopen on the next
        // delivery, without replaying a possibly committed insert.
        insert_row(
            &connection,
            &Uuid::new_v4().to_string(),
            text,
            &Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            context,
            provenance,
        )?;
        // Retain the initialized handle without holding recent transcript
        // pages in the cache between utterances. The insert already committed.
        let _ = connection.execute_batch("PRAGMA shrink_memory;");
        *slot = Some((db_path, connection));
        Ok(())
    }

    pub fn release_idle(&self) {
        // An active delivery must not stall the UI on a connection mutex.
        if let Ok(mut slot) = self.connection.try_lock() {
            *slot = None;
        }
    }
}

pub fn list_history(
    query: Option<String>,
    limit: i64,
    offset: i64,
) -> Result<Vec<HistoryItem>, HistoryError> {
    list_history_from_path(&history_path()?, query, limit, offset)
}

pub fn update_history(id: &str, text: &str) -> Result<(), HistoryError> {
    update_history_at_path(&history_path()?, id, text)
}

pub fn delete_history(id: &str) -> Result<(), HistoryError> {
    delete_history_at_path(&history_path()?, id)
}

pub fn clear_history() -> Result<(), HistoryError> {
    clear_history_at_path(&history_path()?)
}

pub fn get_history_text(id: &str) -> Result<String, HistoryError> {
    get_history_text_at_path(&history_path()?, id)
}

pub(crate) fn open_database(path: &Path) -> Result<Connection, HistoryError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| HistoryError::CreateDir(error.to_string()))?;
    }
    let connection =
        Connection::open(path).map_err(|error| HistoryError::Open(error.to_string()))?;
    connection
        .busy_timeout(DATABASE_BUSY_TIMEOUT)
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    connection
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA journal_size_limit=65536;",
        )
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    initialize_database(&connection)?;
    // With a resident writer we cannot rely on the last connection closing
    // to checkpoint. Set this after schema setup so the first user write
    // checkpoints the setup changes together with the inserted data.
    connection
        .execute_batch("PRAGMA wal_autocheckpoint=1;")
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    Ok(connection)
}

pub(crate) fn initialize_database(connection: &Connection) -> Result<(), HistoryError> {
    connection
        .execute(
            "CREATE TABLE IF NOT EXISTS history_items (
                id TEXT PRIMARY KEY,
                text TEXT NOT NULL,
                created_at TEXT NOT NULL,
                app_name TEXT,
                app_title TEXT,
                char_count INTEGER NOT NULL,
                text_origin TEXT NOT NULL DEFAULT 'asr_direct',
                processor_profile TEXT,
                processor_version TEXT,
                learning_eligible INTEGER NOT NULL DEFAULT 1
            )",
            [],
        )
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    let columns = connection
        .prepare("PRAGMA table_info(history_items)")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    for (column, definition) in [
        ("text_origin", "TEXT NOT NULL DEFAULT 'asr_direct'"),
        ("processor_profile", "TEXT"),
        ("processor_version", "TEXT"),
        ("learning_eligible", "INTEGER NOT NULL DEFAULT 1"),
    ] {
        if !columns.iter().any(|existing| existing == column) {
            connection
                .execute(
                    &format!("ALTER TABLE history_items ADD COLUMN {column} {definition}"),
                    [],
                )
                .map_err(|error| HistoryError::Database(error.to_string()))?;
        }
    }
    connection
        .execute(
            "CREATE INDEX IF NOT EXISTS idx_history_items_created_at
             ON history_items(created_at DESC)",
            [],
        )
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    Ok(())
}

fn insert_row(
    connection: &Connection,
    id: &str,
    text: &str,
    created_at: &str,
    context: &AppContext,
    provenance: &HistoryProvenance,
) -> Result<(), HistoryError> {
    connection
        .execute(
            "INSERT INTO history_items
             (id, text, created_at, app_name, app_title, char_count, text_origin,
              processor_profile, processor_version, learning_eligible)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                text,
                created_at,
                &context.app_name,
                &context.app_title,
                text.chars().count() as i64,
                &provenance.text_origin,
                &provenance.processor_profile,
                &provenance.processor_version,
                provenance.learning_eligible
            ],
        )
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    Ok(())
}

fn list_history_from_path(
    path: &Path,
    query: Option<String>,
    limit: i64,
    offset: i64,
) -> Result<Vec<HistoryItem>, HistoryError> {
    let connection = open_database(path)?;
    let limit = limit.clamp(1, 100);
    let offset = offset.max(0);
    let query = query
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let mut items = Vec::new();
    if let Some(query) = query {
        let pattern = format!("%{query}%");
        let mut statement = connection
            .prepare(
                "SELECT id, text, created_at, app_name, app_title, char_count,
                        text_origin, processor_profile, processor_version, learning_eligible
                 FROM history_items
                 WHERE text LIKE ?1 OR app_name LIKE ?1 OR app_title LIKE ?1
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?2 OFFSET ?3",
            )
            .map_err(|error| HistoryError::Database(error.to_string()))?;
        let rows = statement
            .query_map(params![pattern, limit, offset], row_to_history_item)
            .map_err(|error| HistoryError::Database(error.to_string()))?;
        for row in rows {
            items.push(row.map_err(|error| HistoryError::Database(error.to_string()))?);
        }
    } else {
        let mut statement = connection
            .prepare(
                "SELECT id, text, created_at, app_name, app_title, char_count,
                        text_origin, processor_profile, processor_version, learning_eligible
                 FROM history_items
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?1 OFFSET ?2",
            )
            .map_err(|error| HistoryError::Database(error.to_string()))?;
        let rows = statement
            .query_map(params![limit, offset], row_to_history_item)
            .map_err(|error| HistoryError::Database(error.to_string()))?;
        for row in rows {
            items.push(row.map_err(|error| HistoryError::Database(error.to_string()))?);
        }
    }

    Ok(items)
}

fn update_history_at_path(path: &Path, id: &str, text: &str) -> Result<(), HistoryError> {
    let connection = open_database(path)?;
    let changed = connection
        .execute(
            "UPDATE history_items SET text = ?1, char_count = ?2 WHERE id = ?3",
            params![text, text.chars().count() as i64, id],
        )
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    if changed == 0 {
        return Err(HistoryError::NotFound);
    }
    Ok(())
}

fn delete_history_at_path(path: &Path, id: &str) -> Result<(), HistoryError> {
    let connection = open_database(path)?;
    connection
        .execute("DELETE FROM history_items WHERE id = ?1", params![id])
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    Ok(())
}

fn clear_history_at_path(path: &Path) -> Result<(), HistoryError> {
    let connection = open_database(path)?;
    connection
        .execute("DELETE FROM history_items", [])
        .map_err(|error| HistoryError::Database(error.to_string()))?;
    Ok(())
}

fn get_history_text_at_path(path: &Path, id: &str) -> Result<String, HistoryError> {
    let connection = open_database(path)?;
    connection
        .query_row(
            "SELECT text FROM history_items WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => HistoryError::NotFound,
            other => HistoryError::Database(other.to_string()),
        })
}

fn row_to_history_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryItem> {
    Ok(HistoryItem {
        id: row.get(0)?,
        text: row.get(1)?,
        created_at: row.get(2)?,
        app_name: row.get(3)?,
        app_title: row.get(4)?,
        char_count: row.get(5)?,
        text_origin: row.get(6)?,
        processor_profile: row.get(7)?,
        processor_version: row.get(8)?,
        learning_eligible: row.get::<_, i64>(9)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        (dir, path)
    }

    #[test]
    fn writer_commits_each_delivery_and_preserves_learning_boundaries() {
        let (_dir, path) = test_path();
        let writer = HistoryWriter::default();
        let context = AppContext::default();
        let write = |text: &str, source| writer.insert_at(&path, text, &context, &source).unwrap();
        assert!(!path.exists());
        write("原文", HistoryProvenance::asr_direct());
        {
            let slot = writer.connection.lock().unwrap();
            let db = &slot.as_ref().unwrap().1;
            for (pragma, expected) in [
                ("synchronous", 1),
                ("busy_timeout", 3000),
                ("wal_autocheckpoint", 1),
                ("cache_size", -128),
            ] {
                assert_eq!(
                    db.pragma_query_value(None, pragma, |row| row.get::<_, i64>(0))
                        .unwrap(),
                    expected
                );
            }
        }
        let reader = open_database(&path).unwrap();
        let count = || {
            reader
                .query_row("SELECT COUNT(*) FROM history_items", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        reader.execute_batch("BEGIN").unwrap();
        assert_eq!(count(), 1);
        write("润色", HistoryProvenance::smart_processed("office", "v1"));
        assert_eq!(count(), 1);
        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(count(), 2);
        write("兜底", HistoryProvenance::asr_fallback());
        assert_eq!(count(), 3);
        let items = list_history_from_path(&path, Some("润色".into()), 10, 0).unwrap();
        assert_eq!(items[0].processor_profile.as_deref(), Some("office"));
        assert_eq!(items[0].processor_version.as_deref(), Some("v1"));
        assert_eq!(items[0].char_count, 2);
        assert!(!items[0].learning_eligible);
        writer.release_idle();
        assert!(writer.connection.lock().unwrap().is_none());
        clear_history_at_path(&path).unwrap();
        write("新记录", HistoryProvenance::asr_direct());
        assert_eq!(count(), 1);
        assert_eq!(
            list_history_from_path(&path, None, 10, 0).unwrap()[0].text,
            "新记录"
        );
    }

    #[test]
    fn failed_insert_discards_connection_without_replaying_the_text() {
        let (_dir, path) = test_path();
        let db = open_database(&path).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_insert BEFORE INSERT ON history_items
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
        )
        .unwrap();
        let writer = HistoryWriter::default();
        let write = |text| {
            writer.insert_at(
                &path,
                text,
                &AppContext::default(),
                &HistoryProvenance::asr_direct(),
            )
        };
        assert!(write("failed").is_err());
        assert!(writer.connection.lock().unwrap().is_none());
        db.execute_batch("DROP TRIGGER reject_insert").unwrap();
        write("next").unwrap();
        let items = list_history_from_path(&path, None, 10, 0).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "next");
    }

    #[test]
    #[ignore = "local SQLite delivery timing, run with --ignored --nocapture"]
    fn measure_history_write_latency() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let paths = ["reopen.db", "reuse.db"].map(|name| dir.path().join(name));
        let writer = HistoryWriter::default();
        let mut times = [Vec::new(), Vec::new()];
        for i in 0..=100 {
            for index in [i % 2, 1 - i % 2] {
                let cold = HistoryWriter::default();
                let db = if index == 0 { &cold } else { &writer };
                let start = Instant::now();
                db.insert_at(
                    &paths[index],
                    "今天准备开会",
                    &AppContext::default(),
                    &HistoryProvenance::asr_direct(),
                )
                .unwrap();
                drop(cold);
                if i > 0 {
                    times[index].push(start.elapsed());
                }
            }
        }
        for (index, mut samples) in times.into_iter().enumerate() {
            samples.sort_unstable();
            let count: i64 = open_database(&paths[index])
                .unwrap()
                .query_row("SELECT COUNT(*) FROM history_items", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 101);
            eprintln!(
                "{} p50={:?} p95={:?}",
                paths[index].file_name().unwrap().to_string_lossy(),
                samples[49],
                samples[94]
            );
        }
    }

    #[test]
    fn history_crud_and_search_work() {
        let (_dir, path) = test_path();
        let connection = open_database(&path).unwrap();
        for (id, text, time, app, title) in [
            (
                "first",
                "今天写一段语音输入",
                "09:30:01",
                "notepad.exe",
                "记事本",
            ),
            ("second", "浏览器里的测试", "09:31:01", "chrome.exe", "网页"),
        ] {
            insert_row(
                &connection,
                id,
                text,
                &format!("2026-07-16 {time}"),
                &AppContext {
                    app_name: Some(app.into()),
                    app_title: Some(title.into()),
                },
                &HistoryProvenance::asr_direct(),
            )
            .unwrap();
        }
        drop(connection);

        let all = list_history_from_path(&path, None, 20, 0).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "second");

        let searched = list_history_from_path(&path, Some("记事本".to_string()), 20, 0).unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, "first");

        update_history_at_path(&path, "first", "改过的文本").unwrap();
        assert_eq!(
            get_history_text_at_path(&path, "first").unwrap(),
            "改过的文本"
        );

        delete_history_at_path(&path, "second").unwrap();
        assert_eq!(list_history_from_path(&path, None, 20, 0).unwrap().len(), 1);

        clear_history_at_path(&path).unwrap();
        assert!(list_history_from_path(&path, None, 20, 0)
            .unwrap()
            .is_empty());
    }
}

#[cfg(test)]
mod provenance_migration_tests {
    use super::*;

    #[test]
    fn old_history_schema_migrates_idempotently_with_learning_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "CREATE TABLE history_items (
                    id TEXT PRIMARY KEY,
                    text TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    app_name TEXT,
                    app_title TEXT,
                    char_count INTEGER NOT NULL
                )",
                [],
            )
            .unwrap();

        initialize_database(&connection).unwrap();
        initialize_database(&connection).unwrap();
        connection
            .execute(
                "INSERT INTO history_items (id, text, created_at, char_count)
                 VALUES ('legacy', 'spoken', '2026-08-28 10:00:00', 6)",
                [],
            )
            .unwrap();
        drop(connection);

        let items = list_history_from_path(&path, None, 10, 0).unwrap();
        assert_eq!(items[0].text_origin, HISTORY_ORIGIN_ASR_DIRECT);
        assert!(items[0].learning_eligible);
        assert!(items[0].processor_profile.is_none());
        assert!(items[0].processor_version.is_none());
    }
}
