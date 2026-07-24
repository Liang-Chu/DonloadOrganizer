use rusqlite::{Connection, Result};
use std::sync::Mutex;

use crate::config::app_data_dir;

pub struct Database {
    pub conn: Mutex<Connection>,
}

impl Database {
    pub fn new() -> Result<Self> {
        let db_path = app_data_dir().join("data.db");
        let conn = Connection::open(db_path)?;
        // Wait (instead of instantly failing with SQLITE_BUSY) if another
        // handle briefly holds the lock — e.g. a transient second instance,
        // a backup tool, or antivirus scanning the file.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_tables()?;
        Ok(db)
    }

    fn init_tables(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS activity_log (
                id          TEXT PRIMARY KEY,
                file_path   TEXT NOT NULL,
                file_name   TEXT NOT NULL,
                action      TEXT NOT NULL,
                rule_name   TEXT,
                folder_id   TEXT,
                timestamp   TEXT NOT NULL,
                result      TEXT NOT NULL,
                details     TEXT
            );

            CREATE TABLE IF NOT EXISTS file_index (
                id              TEXT PRIMARY KEY,
                file_path       TEXT NOT NULL UNIQUE,
                folder_id       TEXT NOT NULL,
                file_name       TEXT NOT NULL,
                extension       TEXT,
                size_bytes      INTEGER,
                first_seen      TEXT NOT NULL,
                last_modified   TEXT,
                pending_action  TEXT,
                scheduled_at    TEXT
            );

            CREATE TABLE IF NOT EXISTS undo_history (
                id              TEXT PRIMARY KEY,
                original_path   TEXT NOT NULL,
                current_path    TEXT,
                action          TEXT NOT NULL,
                timestamp       TEXT NOT NULL,
                expires_at      TEXT NOT NULL,
                restored        INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_activity_timestamp ON activity_log(timestamp);
            CREATE INDEX IF NOT EXISTS idx_activity_folder ON activity_log(folder_id);
            CREATE INDEX IF NOT EXISTS idx_file_index_folder ON file_index(folder_id);
            CREATE INDEX IF NOT EXISTS idx_file_index_pending ON file_index(pending_action);
            CREATE INDEX IF NOT EXISTS idx_undo_expires ON undo_history(expires_at);

            CREATE TABLE IF NOT EXISTS rule_metadata (
                rule_id         TEXT NOT NULL,
                folder_id       TEXT NOT NULL,
                created_at      TEXT NOT NULL,
                last_triggered_at TEXT,
                PRIMARY KEY (rule_id, folder_id)
            );

            CREATE TABLE IF NOT EXISTS scheduled_deletions (
                id              TEXT PRIMARY KEY,
                file_path       TEXT NOT NULL,
                folder_id       TEXT NOT NULL,
                rule_name       TEXT NOT NULL,
                file_name       TEXT NOT NULL,
                extension       TEXT,
                size_bytes      INTEGER,
                scheduled_at    TEXT NOT NULL,
                delete_after    TEXT NOT NULL,
                action_type     TEXT NOT NULL DEFAULT 'delete',
                move_destination TEXT,
                keep_source     INTEGER NOT NULL DEFAULT 0,
                rule_priority   INTEGER NOT NULL DEFAULT 0
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_sched_del_file_rule ON scheduled_deletions(file_path, rule_name);
            CREATE INDEX IF NOT EXISTS idx_sched_del_after ON scheduled_deletions(delete_after);
            CREATE INDEX IF NOT EXISTS idx_sched_del_folder ON scheduled_deletions(folder_id);
            ",
        )?;

        // Migration: add columns for existing databases
        let _ = conn.execute_batch("
            ALTER TABLE scheduled_deletions ADD COLUMN action_type TEXT NOT NULL DEFAULT 'delete';
            ALTER TABLE scheduled_deletions ADD COLUMN move_destination TEXT;
        ");
        let _ = conn.execute_batch("
            ALTER TABLE scheduled_deletions ADD COLUMN keep_source INTEGER NOT NULL DEFAULT 0;
        ");

        // Migration: drop old UNIQUE on file_path, add composite unique on (file_path, rule_name).
        // SQLite can't drop inline UNIQUE constraints, so we must recreate the table.
        // Check if the old unique constraint exists by inspecting table_info.
        let needs_rebuild: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_index_list('scheduled_deletions') WHERE origin = 'u' AND name LIKE 'sqlite_autoindex%'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;

        if needs_rebuild {
            let _ = conn.execute_batch("
                CREATE TABLE IF NOT EXISTS scheduled_deletions_new (
                    id              TEXT PRIMARY KEY,
                    file_path       TEXT NOT NULL,
                    folder_id       TEXT NOT NULL,
                    rule_name       TEXT NOT NULL,
                    file_name       TEXT NOT NULL,
                    extension       TEXT,
                    size_bytes      INTEGER,
                    scheduled_at    TEXT NOT NULL,
                    delete_after    TEXT NOT NULL,
                    action_type     TEXT NOT NULL DEFAULT 'delete',
                    move_destination TEXT,
                    keep_source     INTEGER NOT NULL DEFAULT 0,
                    rule_priority   INTEGER NOT NULL DEFAULT 0
                );
                INSERT OR IGNORE INTO scheduled_deletions_new
                    SELECT id, file_path, folder_id, rule_name, file_name, extension, size_bytes,
                           scheduled_at, delete_after,
                           COALESCE(action_type, 'delete'),
                           move_destination,
                           COALESCE(keep_source, 0),
                           COALESCE(rule_priority, 0)
                    FROM scheduled_deletions;
                DROP TABLE scheduled_deletions;
                ALTER TABLE scheduled_deletions_new RENAME TO scheduled_deletions;
                CREATE UNIQUE INDEX IF NOT EXISTS idx_sched_del_file_rule ON scheduled_deletions(file_path, rule_name);
                CREATE INDEX IF NOT EXISTS idx_sched_del_after ON scheduled_deletions(delete_after);
                CREATE INDEX IF NOT EXISTS idx_sched_del_folder ON scheduled_deletions(folder_id);
            ");
            log::info!("Migrated scheduled_deletions table: removed old UNIQUE(file_path), added UNIQUE(file_path, rule_name)");
        }

        // Migration: add rule_priority column for existing databases
        let _ = conn.execute_batch("
            ALTER TABLE scheduled_deletions ADD COLUMN rule_priority INTEGER NOT NULL DEFAULT 0;
        ");

        Ok(())
    }
}

// ── Sub-modules ─────────────────────────────────────────────

mod activity;
mod file_index;
mod metadata;
mod models;
mod scheduled_deletions;
mod storage;
mod undo;

// ── Re-exports ──────────────────────────────────────────────

pub use models::{
    ActivityLogEntry, DbStats, FileIndexEntry, RuleExecutionStats, RuleMetadata,
    ScheduledDeletion, TableQueryResult, UndoEntry,
};
