//! The SQLite backend: one file, WAL mode, safe for the daemon, the fallback client and the
//! operator CLI to open at once.

use crate::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

pub struct SqliteStore {
    conn: Mutex<Connection>,
}

fn e(err: rusqlite::Error) -> StoreError {
    StoreError(err.to_string())
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<SqliteStore> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|x| StoreError(format!("{}: {x}", dir.display())))?;
        }
        Self::init(Connection::open(path).map_err(e)?)
    }

    /// Open an existing store for reading only: no directory or file is created, no migration
    /// runs, and every write fails. For a check made by a release that is not installed yet.
    pub fn open_read_only(path: &Path) -> Result<SqliteStore> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(e)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(e)?;
        Ok(SqliteStore { conn: Mutex::new(conn) })
    }

    pub fn memory() -> Result<SqliteStore> {
        Self::init(Connection::open_in_memory().map_err(e)?)
    }

    fn init(conn: Connection) -> Result<SqliteStore> {
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(e)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;").map_err(e)?;
        migrate(&conn)?;
        Ok(SqliteStore { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn migrate(conn: &Connection) -> Result<()> {
    let have: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(e)?;
    if have as usize >= MIGRATIONS.len() {
        return Ok(());
    }
    // Another process may be migrating the same file: take the write lock, then look again.
    conn.execute_batch("BEGIN IMMEDIATE").map_err(e)?;
    let run = || -> Result<()> {
        let have: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(e)?;
        for (i, (name, sql)) in MIGRATIONS.iter().enumerate().skip(have as usize) {
            conn.execute_batch(sql).map_err(|x| StoreError(format!("migration {name}: {x}")))?;
            conn.execute_batch(&format!("PRAGMA user_version = {}", i + 1)).map_err(e)?;
        }
        Ok(())
    };
    match run() {
        Ok(()) => conn.execute_batch("COMMIT").map_err(e),
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

const AUDIT_COLS: &str =
    "seq, ts_ms, session, event, tool, decision, rule, layer, plugin, grant_name, input_hash, reason, detail, prev, hash";

fn audit_row(r: &rusqlite::Row) -> rusqlite::Result<AuditRecord> {
    Ok(AuditRecord {
        seq: r.get::<_, i64>(0)? as u64,
        body: NewAudit {
            ts_ms: r.get(1)?,
            session: r.get(2)?,
            event: r.get(3)?,
            tool: r.get(4)?,
            decision: r.get(5)?,
            rule: r.get(6)?,
            layer: r.get(7)?,
            plugin: r.get(8)?,
            grant: r.get(9)?,
            input_hash: r.get(10)?,
            reason: r.get(11)?,
            detail: r.get(12)?,
        },
        prev: r.get(13)?,
        hash: r.get(14)?,
    })
}

const GRANT_COLS: &str =
    "id, name, session, status, rule, reason, requested_ms, decided_ms, expires_ms, decided_by, receipt, requested_scope, requested_duration_ms";

fn grant_row(r: &rusqlite::Row) -> rusqlite::Result<Grant> {
    Ok(Grant {
        id: r.get(0)?,
        name: r.get(1)?,
        session: r.get(2)?,
        status: r.get(3)?,
        rule: r.get(4)?,
        reason: r.get(5)?,
        requested_ms: r.get(6)?,
        decided_ms: r.get(7)?,
        expires_ms: r.get(8)?,
        decided_by: r.get(9)?,
        receipt: r.get(10)?,
        requested_scope: r.get(11)?,
        requested_duration_ms: r.get(12)?,
    })
}

impl Store for SqliteStore {
    fn backend(&self) -> &'static str {
        "sqlite"
    }

    fn audit_append(&self, a: &NewAudit) -> Result<AuditRecord> {
        let mut conn = self.conn();
        // IMMEDIATE: the chain's previous hash is read under the write lock.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(e)?;
        let prev: String = tx
            .query_row("SELECT hash FROM audit ORDER BY seq DESC LIMIT 1", [], |r| r.get(0))
            .optional()
            .map_err(e)?
            .unwrap_or_else(|| GENESIS.to_string());
        let hash = chain_hash(&prev, a);
        tx.prepare_cached(
            "INSERT INTO audit (ts_ms, session, event, tool, decision, rule, layer, plugin, grant_name, input_hash, \
             reason, detail, prev, hash) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        )
        .map_err(e)?
        .execute(params![
            a.ts_ms,
            a.session,
            a.event,
            a.tool,
            a.decision,
            a.rule,
            a.layer,
            a.plugin,
            a.grant,
            a.input_hash,
            a.reason,
            a.detail,
            prev,
            hash
        ])
        .map_err(e)?;
        let seq = tx.last_insert_rowid() as u64;
        tx.commit().map_err(e)?;
        Ok(AuditRecord { seq, body: a.clone(), prev, hash })
    }

    fn audit_query(&self, q: &AuditQuery) -> Result<Vec<AuditRecord>> {
        let conn = self.conn();
        let limit = if q.limit == 0 { -1 } else { q.limit as i64 };
        let order = if q.newest { "DESC" } else { "ASC" };
        let sql = format!(
            "SELECT {AUDIT_COLS} FROM audit WHERE seq > ?1 AND (?2 IS NULL OR session = ?2) \
             AND (?3 IS NULL OR decision = ?3) ORDER BY seq {order} LIMIT ?4"
        );
        let mut st = conn.prepare_cached(&sql).map_err(e)?;
        let mut rows: Vec<AuditRecord> = st
            .query_map(params![q.after_seq as i64, q.session, q.decision, limit], audit_row)
            .map_err(e)?
            .collect::<rusqlite::Result<_>>()
            .map_err(e)?;
        if q.newest {
            rows.reverse();
        }
        Ok(rows)
    }

    fn grant_put(&self, g: &Grant) -> Result<()> {
        self.conn()
            .execute(
                &format!(
                    "INSERT OR REPLACE INTO grants ({GRANT_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"
                ),
                params![
                    g.id,
                    g.name,
                    g.session,
                    g.status,
                    g.rule,
                    g.reason,
                    g.requested_ms,
                    g.decided_ms,
                    g.expires_ms,
                    g.decided_by,
                    g.receipt,
                    g.requested_scope,
                    g.requested_duration_ms
                ],
            )
            .map(|_| ())
            .map_err(e)
    }

    fn grant_decide(&self, g: &Grant, from_status: &str) -> Result<bool> {
        // One statement: two operators (or the console and the CLI) cannot both decide a request.
        self.conn()
            .execute(
                "UPDATE grants SET session = ?1, status = ?2, decided_ms = ?3, expires_ms = ?4, decided_by = ?5, \
                 receipt = ?6 WHERE id = ?7 AND status = ?8",
                params![g.session, g.status, g.decided_ms, g.expires_ms, g.decided_by, g.receipt, g.id, from_status],
            )
            .map(|changed| changed == 1)
            .map_err(e)
    }

    fn grant_get(&self, id: &str) -> Result<Option<Grant>> {
        self.conn()
            .query_row(&format!("SELECT {GRANT_COLS} FROM grants WHERE id = ?1"), [id], grant_row)
            .optional()
            .map_err(e)
    }

    fn grant_list(&self, status: Option<&str>) -> Result<Vec<Grant>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(&format!(
                "SELECT {GRANT_COLS} FROM grants WHERE (?1 IS NULL OR status = ?1) ORDER BY requested_ms, id"
            ))
            .map_err(e)?;
        let rows = st.query_map([status], grant_row).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
        Ok(rows)
    }

    fn meter_add(&self, m: &MeterRow) -> Result<()> {
        self.conn()
            .execute(
                "INSERT INTO meter (ts_ms, session, plugin, model, purpose, input_tokens, output_tokens, usd, list_price) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    m.ts_ms, m.session, m.plugin, m.model, m.purpose, m.input_tokens as i64, m.output_tokens as i64,
                    m.usd, m.list_price
                ],
            )
            .map(|_| ())
            .map_err(e)
    }

    fn meter_spend_since(&self, since_ms: i64) -> Result<f64> {
        self.conn()
            .prepare_cached("SELECT COALESCE(SUM(usd), 0) FROM meter WHERE ts_ms >= ?1 AND list_price = 0")
            .map_err(e)?
            .query_row([since_ms], |r| r.get(0))
            .map_err(e)
    }

    fn meter_rows(&self, since_ms: i64, limit: usize) -> Result<Vec<MeterRow>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT ts_ms, session, plugin, model, purpose, input_tokens, output_tokens, usd, list_price, id \
                 FROM meter WHERE ts_ms >= ?1 ORDER BY id LIMIT ?2",
            )
            .map_err(e)?;
        let rows = st
            .query_map(params![since_ms, if limit == 0 { -1 } else { limit as i64 }], |r| {
                Ok(MeterRow {
                    ts_ms: r.get(0)?,
                    session: r.get(1)?,
                    plugin: r.get(2)?,
                    model: r.get(3)?,
                    purpose: r.get(4)?,
                    input_tokens: r.get::<_, i64>(5)? as u64,
                    output_tokens: r.get::<_, i64>(6)? as u64,
                    usd: r.get(7)?,
                    list_price: r.get(8)?,
                    id: r.get(9)?,
                })
            })
            .map_err(e)?
            .collect::<rusqlite::Result<_>>()
            .map_err(e)?;
        Ok(rows)
    }

    fn meter_unpriced_since(&self, since_ms: i64) -> Result<u64> {
        self.conn()
            .prepare_cached("SELECT COUNT(*) FROM meter WHERE ts_ms >= ?1 AND usd IS NULL AND list_price = 0")
            .map_err(e)?
            .query_row([since_ms], |r| r.get::<_, i64>(0))
            .map(|n| n as u64)
            .map_err(e)
    }

    fn meter_price(&self, id: i64, usd: f64) -> Result<()> {
        self.conn()
            .execute("UPDATE meter SET usd = ?2 WHERE id = ?1 AND usd IS NULL", params![id, usd])
            .map(|_| ())
            .map_err(e)
    }

    fn usage_add(&self, plugin: &str, day: &str, wall_us: u64, timeout: bool, error: bool) -> Result<()> {
        self.conn()
            .prepare_cached(
                "INSERT INTO plugin_usage (plugin, day, calls, wall_us_total, wall_us_max, timeouts, errors) \
                 VALUES (?1, ?2, 1, ?3, ?3, ?4, ?5) ON CONFLICT(plugin, day) DO UPDATE SET calls = calls + 1, \
                 wall_us_total = wall_us_total + ?3, wall_us_max = MAX(wall_us_max, ?3), \
                 timeouts = timeouts + ?4, errors = errors + ?5",
            )
            .map_err(e)?
            .execute(params![plugin, day, wall_us as i64, timeout as i64, error as i64])
            .map(|_| ())
            .map_err(e)
    }

    fn usage_list(&self) -> Result<Vec<PluginUsage>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT plugin, day, calls, wall_us_total, wall_us_max, timeouts, errors FROM plugin_usage \
                 ORDER BY plugin, day",
            )
            .map_err(e)?;
        let rows = st
            .query_map([], |r| {
                Ok(PluginUsage {
                    plugin: r.get(0)?,
                    day: r.get(1)?,
                    calls: r.get::<_, i64>(2)? as u64,
                    wall_us_total: r.get::<_, i64>(3)? as u64,
                    wall_us_max: r.get::<_, i64>(4)? as u64,
                    timeouts: r.get::<_, i64>(5)? as u64,
                    errors: r.get::<_, i64>(6)? as u64,
                })
            })
            .map_err(e)?
            .collect::<rusqlite::Result<_>>()
            .map_err(e)?;
        Ok(rows)
    }

    fn kv_get(&self, ns: &str, key: &str) -> Result<Option<String>> {
        self.conn()
            .prepare_cached("SELECT value FROM kv WHERE ns = ?1 AND key = ?2")
            .map_err(e)?
            .query_row([ns, key], |r| r.get(0))
            .optional()
            .map_err(e)
    }

    fn kv_put(&self, ns: &str, key: &str, value: &str, now_ms: i64) -> Result<()> {
        self.conn()
            .prepare_cached("INSERT OR REPLACE INTO kv (ns, key, value, updated_ms) VALUES (?1, ?2, ?3, ?4)")
            .map_err(e)?
            .execute(params![ns, key, value, now_ms])
            .map(|_| ())
            .map_err(e)
    }

    fn kv_list(&self, ns: &str, prefix: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached("SELECT key, value FROM kv WHERE ns = ?1 AND substr(key, 1, length(?2)) = ?2 ORDER BY key")
            .map_err(e)?;
        let rows = st
            .query_map([ns, prefix], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(e)?
            .collect::<rusqlite::Result<_>>()
            .map_err(e)?;
        Ok(rows)
    }

    fn kv_delete(&self, ns: &str, key: &str) -> Result<()> {
        self.conn().execute("DELETE FROM kv WHERE ns = ?1 AND key = ?2", [ns, key]).map(|_| ()).map_err(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_the_backend_suite() {
        crate::suite::run(&|| Box::new(SqliteStore::memory().unwrap()));
    }

    /// Seeded red: the database itself refuses to change or drop an audit record.
    #[test]
    fn audit_rows_cannot_be_changed_or_deleted() {
        let s = SqliteStore::memory().unwrap();
        s.audit_append(&NewAudit { event: "pre_tool".into(), decision: "deny".into(), ..NewAudit::default() }).unwrap();
        let conn = s.conn();
        assert!(conn.execute("UPDATE audit SET decision = 'allow'", []).is_err());
        assert!(conn.execute("DELETE FROM audit", []).is_err());
    }

    #[test]
    fn two_handles_on_one_file_share_one_chain() {
        let dir = std::env::temp_dir().join(format!("rita-store-test-{}", std::process::id()));
        let path = dir.join("rita.db");
        let a = SqliteStore::open(&path).unwrap();
        let b = SqliteStore::open(&path).unwrap();
        for i in 0..10 {
            let s = if i % 2 == 0 { &a } else { &b };
            s.audit_append(&NewAudit { event: "prompt".into(), decision: "allow".into(), ..NewAudit::default() })
                .unwrap();
        }
        let all = a.audit_query(&AuditQuery::default()).unwrap();
        assert_eq!(all.len(), 10);
        assert_eq!(verify_chain(&all), Ok(()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Seeded red: a read-only handle reads what the writer wrote and can write nothing.
    #[test]
    fn a_read_only_handle_reads_and_never_writes() {
        let dir = std::env::temp_dir().join(format!("rita-store-ro-{}", std::process::id()));
        let path = dir.join("rita.db");
        assert!(SqliteStore::open_read_only(&path).is_err(), "no file: nothing is created");
        assert!(!dir.exists());
        let w = SqliteStore::open(&path).unwrap();
        w.kv_put("core", "k", "v", 1).unwrap();
        let r = SqliteStore::open_read_only(&path).unwrap();
        assert_eq!(r.kv_get("core", "k").unwrap().as_deref(), Some("v"));
        assert!(r.kv_put("core", "k", "w", 2).is_err());
        assert!(r.audit_append(&NewAudit::default()).is_err());
        assert_eq!(w.kv_get("core", "k").unwrap().as_deref(), Some("v"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
