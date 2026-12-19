//! Dedicated SQLite worker thread managing L2 cache and history persistence.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use rstrans_protocol::types::HistoryEntry;
use rusqlite::{Connection, params};
use tokio::sync::oneshot;

use crate::error::CacheError;

const SECS_PER_DAY: u64 = 86_400;

/// Storage backend selection for the SQLite L2 tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheBackend {
    /// Persist SQLite database at the given file path (parent directories created as needed).
    Persistent(PathBuf),
    /// Ephemeral in-memory SQLite database suitable for tests or stateless runs.
    InMemory,
}

#[derive(Debug, Clone)]
pub(crate) struct LookupRequest {
    pub(crate) index: usize,
    pub(crate) digest: String,
}

#[derive(Debug, Clone)]
pub(crate) struct LookupHit {
    pub(crate) index: usize,
    pub(crate) digest: String,
    pub(crate) translated: String,
    pub(crate) created_at: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct PutRecord {
    pub(crate) digest: String,
    pub(crate) provider_id: String,
    pub(crate) source_lang: String,
    pub(crate) target_lang: String,
    pub(crate) mode: String,
    pub(crate) translated: String,
}

#[derive(Debug, Clone)]
pub(crate) struct HistoryInsert {
    pub(crate) source_text: String,
    pub(crate) translated_text: String,
    pub(crate) source_lang: String,
    pub(crate) target_lang: String,
    pub(crate) provider_id: String,
    pub(crate) max_entries: usize,
    pub(crate) now_secs: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct DiskStats {
    pub(crate) disk_entries: usize,
    pub(crate) history_entries: usize,
    pub(crate) db_size_bytes: u64,
}

pub(crate) enum WorkerCommand {
    GetBatch {
        lookups: Vec<LookupRequest>,
        now_secs: i64,
        ttl_days: u64,
        reply: oneshot::Sender<Result<Vec<LookupHit>, CacheError>>,
    },
    PutBatch {
        records: Vec<PutRecord>,
        now_secs: i64,
        max_disk_entries: usize,
        reply: oneshot::Sender<Result<(), CacheError>>,
    },
    Stats {
        reply: oneshot::Sender<Result<DiskStats, CacheError>>,
    },
    ClearTranslations {
        reply: oneshot::Sender<Result<(), CacheError>>,
    },
    RecordHistory {
        entry: HistoryInsert,
        reply: oneshot::Sender<Result<(), CacheError>>,
    },
    ListHistory {
        query: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<HistoryEntry>, CacheError>>,
    },
    ClearHistory {
        reply: oneshot::Sender<Result<(), CacheError>>,
    },
    EnforceMaxDisk {
        max_disk_entries: usize,
        reply: oneshot::Sender<Result<(), CacheError>>,
    },
    Shutdown {
        reply: Option<oneshot::Sender<Result<(), CacheError>>>,
    },
}

pub(crate) fn spawn_worker(
    backend: CacheBackend,
) -> Result<(mpsc::Sender<WorkerCommand>, JoinHandle<()>), CacheError> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), CacheError>>(1);

    let handle = thread::Builder::new()
        .name("rstrans-cache-sqlite".to_owned())
        .spawn(move || {
            let mut db = match open_database(&backend) {
                Ok(conn) => {
                    let _ = ready_tx.send(Ok(()));
                    DbWorker { conn, backend }
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            db.run_loop(&cmd_rx);
        })?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok((cmd_tx, handle)),
        Ok(Err(err)) => {
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = handle.join();
            Err(CacheError::WorkerPanicked)
        }
    }
}

pub(crate) fn is_expired(created_at: i64, now_secs: i64, ttl_days: u64) -> bool {
    if ttl_days == 0 {
        return false;
    }
    let ttl_secs = i64::try_from(ttl_days.saturating_mul(SECS_PER_DAY)).unwrap_or(i64::MAX);
    now_secs.saturating_sub(created_at) >= ttl_secs
}

fn open_database(backend: &CacheBackend) -> Result<Connection, CacheError> {
    let conn = match backend {
        CacheBackend::Persistent(path) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let conn = Connection::open(path)?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;\
                 PRAGMA synchronous = NORMAL;\
                 PRAGMA foreign_keys = ON;\
                 PRAGMA busy_timeout = 5000;",
            )?;
            conn
        }
        CacheBackend::InMemory => {
            let conn = Connection::open_in_memory()?;
            conn.execute_batch(
                "PRAGMA synchronous = NORMAL;\
                 PRAGMA foreign_keys = ON;",
            )?;
            conn
        }
    };

    init_schema(&conn)?;
    Ok(conn)
}

fn init_schema(conn: &Connection) -> Result<(), CacheError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS translations (
            cache_key TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            source_lang TEXT NOT NULL,
            target_lang TEXT NOT NULL,
            mode TEXT NOT NULL,
            translated TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            last_accessed INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_translations_last_accessed
            ON translations(last_accessed);

        CREATE TABLE IF NOT EXISTS history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_text TEXT NOT NULL,
            translated_text TEXT NOT NULL,
            source_lang TEXT NOT NULL,
            target_lang TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_history_created_at
            ON history(created_at);",
    )?;
    Ok(())
}

struct DbWorker {
    conn: Connection,
    backend: CacheBackend,
}

impl DbWorker {
    fn run_loop(&mut self, cmd_rx: &mpsc::Receiver<WorkerCommand>) {
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                WorkerCommand::GetBatch {
                    lookups,
                    now_secs,
                    ttl_days,
                    reply,
                } => {
                    let _ = reply.send(self.get_batch(&lookups, now_secs, ttl_days));
                }
                WorkerCommand::PutBatch {
                    records,
                    now_secs,
                    max_disk_entries,
                    reply,
                } => {
                    let _ = reply.send(self.put_batch(&records, now_secs, max_disk_entries));
                }
                WorkerCommand::Stats { reply } => {
                    let _ = reply.send(self.stats());
                }
                WorkerCommand::ClearTranslations { reply } => {
                    let _ = reply.send(self.clear_translations());
                }
                WorkerCommand::RecordHistory { entry, reply } => {
                    let _ = reply.send(self.record_history(&entry));
                }
                WorkerCommand::ListHistory {
                    query,
                    limit,
                    reply,
                } => {
                    let _ = reply.send(self.list_history(query.as_deref(), limit));
                }
                WorkerCommand::ClearHistory { reply } => {
                    let _ = reply.send(self.clear_history());
                }
                WorkerCommand::EnforceMaxDisk {
                    max_disk_entries,
                    reply,
                } => {
                    let _ = reply.send(self.enforce_max_disk_entries(max_disk_entries));
                }
                WorkerCommand::Shutdown { reply } => {
                    let result = self.checkpoint_wal();
                    if let Some(tx) = reply {
                        let _ = tx.send(result);
                    }
                    break;
                }
            }
        }
        // Best-effort WAL checkpoint if all senders dropped without explicit Shutdown.
        if let Err(err) = self.checkpoint_wal() {
            tracing::warn!(error = %err, "WAL checkpoint failed during cache worker exit");
        }
    }

    fn get_batch(
        &mut self,
        lookups: &[LookupRequest],
        now_secs: i64,
        ttl_days: u64,
    ) -> Result<Vec<LookupHit>, CacheError> {
        if lookups.is_empty() {
            return Ok(Vec::new());
        }

        let tx = self.conn.transaction()?;
        let mut hits = Vec::new();
        let mut expired_keys = Vec::new();

        {
            let mut select_stmt = tx.prepare_cached(
                "SELECT translated, created_at FROM translations WHERE cache_key = ?1",
            )?;
            let mut touch_stmt = tx.prepare_cached(
                "UPDATE translations SET last_accessed = ?1 WHERE cache_key = ?2",
            )?;

            for lookup in lookups {
                let mut rows = select_stmt.query(params![lookup.digest])?;
                if let Some(row) = rows.next()? {
                    let translated: String = row.get(0)?;
                    let created_at: i64 = row.get(1)?;
                    if is_expired(created_at, now_secs, ttl_days) {
                        expired_keys.push(lookup.digest.clone());
                    } else {
                        touch_stmt.execute(params![now_secs, lookup.digest])?;
                        hits.push(LookupHit {
                            index: lookup.index,
                            digest: lookup.digest.clone(),
                            translated,
                            created_at,
                        });
                    }
                }
            }
        }

        if !expired_keys.is_empty() {
            let mut del_stmt =
                tx.prepare_cached("DELETE FROM translations WHERE cache_key = ?1")?;
            for key in expired_keys {
                del_stmt.execute(params![key])?;
            }
        }

        tx.commit()?;
        Ok(hits)
    }

    fn put_batch(
        &mut self,
        records: &[PutRecord],
        now_secs: i64,
        max_disk_entries: usize,
    ) -> Result<(), CacheError> {
        if records.is_empty() {
            return Ok(());
        }
        if max_disk_entries == 0 {
            return self.enforce_max_disk_entries(0);
        }

        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO translations (
                    cache_key, provider_id, source_lang, target_lang, mode,
                    translated, created_at, last_accessed
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT(cache_key) DO UPDATE SET
                    provider_id = excluded.provider_id,
                    source_lang = excluded.source_lang,
                    target_lang = excluded.target_lang,
                    mode = excluded.mode,
                    translated = excluded.translated,
                    created_at = excluded.created_at,
                    last_accessed = excluded.last_accessed",
            )?;

            for record in records {
                upsert.execute(params![
                    record.digest,
                    record.provider_id,
                    record.source_lang,
                    record.target_lang,
                    record.mode,
                    record.translated,
                    now_secs,
                ])?;
            }
        }

        evict_excess_translations(&tx, max_disk_entries)?;
        tx.commit()?;
        Ok(())
    }

    fn enforce_max_disk_entries(&mut self, max_disk_entries: usize) -> Result<(), CacheError> {
        let tx = self.conn.transaction()?;
        evict_excess_translations(&tx, max_disk_entries)?;
        tx.commit()?;
        Ok(())
    }

    fn stats(&self) -> Result<DiskStats, CacheError> {
        let disk_entries = query_count(&self.conn, "SELECT COUNT(*) FROM translations")?;
        let history_entries = query_count(&self.conn, "SELECT COUNT(*) FROM history")?;
        let db_size_bytes = match &self.backend {
            CacheBackend::Persistent(path) => persistent_db_size(path),
            CacheBackend::InMemory => in_memory_db_size(&self.conn),
        };

        Ok(DiskStats {
            disk_entries,
            history_entries,
            db_size_bytes,
        })
    }

    fn clear_translations(&self) -> Result<(), CacheError> {
        self.conn.execute("DELETE FROM translations", [])?;
        Ok(())
    }

    fn record_history(&mut self, entry: &HistoryInsert) -> Result<(), CacheError> {
        if entry.max_entries == 0 {
            return Ok(());
        }

        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO history (
                source_text, translated_text, source_lang, target_lang, provider_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                entry.source_text,
                entry.translated_text,
                entry.source_lang,
                entry.target_lang,
                entry.provider_id,
                entry.now_secs,
            ],
        )?;

        let count = query_count(&tx, "SELECT COUNT(*) FROM history")?;
        if count > entry.max_entries {
            let excess = i64::try_from(count - entry.max_entries).unwrap_or(i64::MAX);
            tx.execute(
                "DELETE FROM history
                 WHERE id IN (
                     SELECT id FROM history
                     ORDER BY created_at ASC, id ASC
                     LIMIT ?1
                 )",
                params![excess],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    fn list_history(
        &self,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, CacheError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let needle = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);

        let mut results = Vec::new();
        if let Some(needle) = needle {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, source_text, translated_text, source_lang, target_lang, provider_id, created_at
                 FROM history
                 ORDER BY created_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], map_history_row)?;
            for row in rows {
                let entry = row?;
                if entry.source_text.to_lowercase().contains(&needle)
                    || entry.translated_text.to_lowercase().contains(&needle)
                {
                    results.push(entry);
                    if results.len() >= limit {
                        break;
                    }
                }
            }
        } else {
            let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, source_text, translated_text, source_lang, target_lang, provider_id, created_at
                 FROM history
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![sql_limit], map_history_row)?;
            for row in rows {
                results.push(row?);
            }
        }

        Ok(results)
    }

    fn clear_history(&self) -> Result<(), CacheError> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    fn checkpoint_wal(&self) -> Result<(), CacheError> {
        if matches!(self.backend, CacheBackend::Persistent(_)) {
            let mut stmt = self.conn.prepare("PRAGMA wal_checkpoint(TRUNCATE)")?;
            let mut rows = stmt.query([])?;
            let _ = rows.next()?;
        }
        Ok(())
    }
}

fn evict_excess_translations(conn: &Connection, max_disk_entries: usize) -> Result<(), CacheError> {
    if max_disk_entries == 0 {
        conn.execute("DELETE FROM translations", [])?;
        return Ok(());
    }

    let count = query_count(conn, "SELECT COUNT(*) FROM translations")?;
    if count > max_disk_entries {
        let excess = i64::try_from(count - max_disk_entries).unwrap_or(i64::MAX);
        conn.execute(
            "DELETE FROM translations
             WHERE cache_key IN (
                 SELECT cache_key FROM translations
                 ORDER BY last_accessed ASC, created_at ASC, cache_key ASC
                 LIMIT ?1
             )",
            params![excess],
        )?;
    }
    Ok(())
}

fn map_history_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        source_text: row.get(1)?,
        translated_text: row.get(2)?,
        source_lang: row.get(3)?,
        target_lang: row.get(4)?,
        provider_id: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn query_count(conn: &Connection, sql: &str) -> Result<usize, CacheError> {
    let count: i64 = conn.query_row(sql, [], |row| row.get(0))?;
    usize::try_from(count)
        .map_err(|_| CacheError::InvalidData(format!("negative row count: {count}")))
}

fn persistent_db_size(path: &Path) -> u64 {
    let mut total = file_len_or_zero(path);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    total = total.saturating_add(file_len_or_zero(Path::new(&wal)));

    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    total = total.saturating_add(file_len_or_zero(Path::new(&shm)));
    total
}

fn file_len_or_zero(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

fn in_memory_db_size(conn: &Connection) -> u64 {
    let page_count: i64 = conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .unwrap_or(0);
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap_or(0);
    let count = u64::try_from(page_count).unwrap_or(0);
    let size = u64::try_from(page_size).unwrap_or(0);
    count.saturating_mul(size)
}
