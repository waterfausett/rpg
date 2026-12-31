use crate::event::{Event, EventKind, Source};
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

const SCHEMA_VERSION: &str = "6";

/// SQLite-backed store. Timestamps are stored as fixed-width RFC3339 UTC
/// strings with millisecond precision, which sort lexicographically.
pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct NewUnlock {
    pub rule_id: String,
    pub name: String,
    pub tier: String,
    pub xp: u64,
    pub context: serde_json::Value,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UnlockRow {
    pub id: i64,
    pub rule_id: String,
    pub name: String,
    pub tier: String,
    pub xp: u64,
    pub context: serde_json::Value,
    pub flavor_text: Option<String>,
    pub ts: DateTime<Utc>,
}

/// One skill's lifetime XP (see `Store::skill_totals`).
#[derive(Debug, Clone, PartialEq)]
pub struct SkillTotal {
    pub skill_id: String,
    /// The name it was last credited under.
    pub name: String,
    pub xp: u64,
    pub last_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct EventRow {
    pub event: Event,
    /// Total XP the event earned.
    pub xp: u64,
    /// The ledger entries behind `xp`, in the order they were awarded.
    pub gains: Vec<Gain>,
}

/// One ledger entry. `tier` is set when the entry is an achievement's reward: it comes from the
/// unlock the ledger row points at (`xp_ledger.unlock_id`).
#[derive(Debug, Clone, PartialEq)]
pub struct Gain {
    pub reason: String,
    pub amount: u64,
    pub tier: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewQuest {
    pub quest_id: String,
    pub name: String,
    pub tier: String,
    pub trigger_event_id: String,
    pub binding: serde_json::Value,
    pub steps: serde_json::Value,
    pub accepted_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub chain_at_start: u32,
    pub multiplier: f64,
    pub xp: u64,
}

/// A stored quest attempt. `status` is `active`, `completed`, `failed` or `cancelled`.
#[derive(Debug, Clone)]
pub struct QuestRow {
    pub id: i64,
    pub quest_id: String,
    pub name: String,
    pub tier: String,
    pub status: String,
    pub trigger_event_id: String,
    pub binding: serde_json::Value,
    pub steps: serde_json::Value,
    /// Matches so far, one count per step.
    pub progress: Vec<u32>,
    pub accepted_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub chain_at_start: u32,
    pub multiplier: f64,
    pub xp: u64,
    pub resolved_at: Option<DateTime<Utc>>,
    pub result_event_id: Option<String>,
}

const QUEST_COLS: &str = "id, quest_id, name, tier, status, trigger_event_id, binding, steps, progress, accepted_at,      deadline, chain_at_start, multiplier, xp, resolved_at, result_event_id";

fn quest_from_row(r: &rusqlite::Row) -> rusqlite::Result<QuestRow> {
    Ok(QuestRow {
        id: r.get(0)?,
        quest_id: r.get(1)?,
        name: r.get(2)?,
        tier: r.get(3)?,
        status: r.get(4)?,
        trigger_event_id: r.get(5)?,
        binding: json_from(&r.get::<_, String>(6)?)?,
        steps: json_from(&r.get::<_, String>(7)?)?,
        progress: serde_json::from_str(&r.get::<_, String>(8)?).map_err(conv_err)?,
        accepted_at: parse_ts(&r.get::<_, String>(9)?)?,
        deadline: parse_ts(&r.get::<_, String>(10)?)?,
        chain_at_start: r.get::<_, i64>(11)?.max(0) as u32,
        multiplier: r.get(12)?,
        xp: r.get::<_, i64>(13)?.max(0) as u64,
        resolved_at: r.get::<_, Option<String>>(14)?.map(|s| parse_ts(&s)).transpose()?,
        result_event_id: r.get(15)?,
    })
}

fn conv_err<E: std::error::Error + Send + Sync + 'static>(e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

fn ts_str(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).map_err(conv_err)
}

fn enum_from<T: serde::de::DeserializeOwned>(s: &str) -> rusqlite::Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).map_err(conv_err)
}

fn source_str(s: Source) -> &'static str {
    match s {
        Source::Git => "git",
        Source::Github => "github",
        Source::Agent => "agent",
        Source::Quest => "quest",
        Source::Health => "health",
        Source::Phone => "phone",
    }
}

fn json_from(s: &str) -> rusqlite::Result<serde_json::Value> {
    serde_json::from_str(s).map_err(conv_err)
}

const EVENT_COLS: &str = "e.id, e.kind, e.ts, e.source, e.repo, e.backfill, e.data";

fn event_from_row(r: &rusqlite::Row) -> rusqlite::Result<Event> {
    Ok(Event {
        id: r.get(0)?,
        kind: enum_from(&r.get::<_, String>(1)?)?,
        ts: parse_ts(&r.get::<_, String>(2)?)?,
        source: enum_from(&r.get::<_, String>(3)?)?,
        repo: r.get(4)?,
        backfill: r.get::<_, i64>(5)? != 0,
        data: json_from(&r.get::<_, String>(6)?)?,
    })
}

/// Which stored events are in one repo: those from the folder `path`, and with `github`
/// (`owner/name`, ignoring ASCII case, as GitHub does) also those from its worktrees and other
/// clones. The path still matters then: events from before the repo had an origin only have that.
#[derive(Debug, Clone, Copy)]
pub struct RepoScope<'a> {
    pub path: &'a str,
    pub github: Option<&'a str>,
}

impl RepoScope<'_> {
    /// The SQL condition, taking `path` and then `github` if there is one. Only the folder is
    /// indexed: with `github` a query reads the kind's events in order until it has enough.
    fn sql(&self) -> &'static str {
        match self.github {
            Some(_) => " AND (e.repo = ? OR json_extract(e.data, '$.github_repo') = ? COLLATE NOCASE)",
            None => " AND e.repo = ?",
        }
    }
}

/// Only the folder.
impl<'a> From<&'a str> for RepoScope<'a> {
    fn from(path: &'a str) -> Self {
        RepoScope { path, github: None }
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Store> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS events(
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, ts TEXT NOT NULL, source TEXT NOT NULL,
                repo TEXT, backfill INTEGER NOT NULL DEFAULT 0, data TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_events_kind_ts ON events(kind, ts);
             CREATE INDEX IF NOT EXISTS idx_events_kind_repo_ts ON events(kind, repo, ts);
             CREATE TABLE IF NOT EXISTS xp_ledger(
                id INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL,
                amount INTEGER NOT NULL, reason TEXT NOT NULL, ts TEXT NOT NULL, unlock_id INTEGER);
             CREATE INDEX IF NOT EXISTS idx_ledger_event ON xp_ledger(event_id);
             CREATE TABLE IF NOT EXISTS unlocks(
                id INTEGER PRIMARY KEY AUTOINCREMENT, rule_id TEXT NOT NULL, name TEXT NOT NULL,
                tier TEXT NOT NULL, xp INTEGER NOT NULL, context TEXT NOT NULL,
                flavor_text TEXT, ts TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_unlocks_rule ON unlocks(rule_id);
             CREATE TABLE IF NOT EXISTS skill_xp(
                id INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL, skill_id TEXT NOT NULL,
                name TEXT NOT NULL, amount INTEGER NOT NULL, ts TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_skill_xp_skill ON skill_xp(skill_id);
             CREATE TABLE IF NOT EXISTS records(metric TEXT PRIMARY KEY, value REAL NOT NULL, ts TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS quests(
                id INTEGER PRIMARY KEY AUTOINCREMENT, quest_id TEXT NOT NULL, name TEXT NOT NULL, tier TEXT NOT NULL,
                status TEXT NOT NULL, trigger_event_id TEXT NOT NULL, binding TEXT NOT NULL, steps TEXT NOT NULL,
                progress TEXT NOT NULL, accepted_at TEXT NOT NULL, deadline TEXT NOT NULL,
                chain_at_start INTEGER NOT NULL, multiplier REAL NOT NULL, xp INTEGER NOT NULL,
                resolved_at TEXT, result_event_id TEXT);
             CREATE INDEX IF NOT EXISTS idx_quests_status ON quests(status);
             CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tallies(
                rule_id TEXT NOT NULL, key TEXT NOT NULL, upto INTEGER NOT NULL, state TEXT NOT NULL,
                PRIMARY KEY(rule_id, key));",
        )?;
        conn.execute("INSERT OR IGNORE INTO meta(key, value) VALUES('schema_version', ?1)", params![SCHEMA_VERSION])?;
        Self::migrate(&conn)?;
        Ok(Store { conn: Mutex::new(conn) })
    }

    /// Bring an older database up to `SCHEMA_VERSION`.
    fn migrate(conn: &Connection) -> Result<()> {
        let version = || -> Result<String> {
            Ok(conn.query_row("SELECT value FROM meta WHERE key='schema_version'", [], |r| r.get(0))?)
        };
        if version()? == "1" {
            // v2: repos are normalized at ingest; rewrite the ones stored before that.
            let tx = conn.unchecked_transaction()?;
            let repos: Vec<String> = {
                let mut st = tx.prepare("SELECT DISTINCT repo FROM events WHERE repo IS NOT NULL")?;
                let rows = st.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for r in repos {
                let n = crate::event::normalize_repo(&r);
                if n != r {
                    tx.execute("UPDATE events SET repo=?1 WHERE repo=?2", params![n, r])?;
                }
            }
            tx.execute("UPDATE meta SET value='2' WHERE key='schema_version'", [])?;
            tx.commit()?;
        }
        if version()? == "2" {
            // v3: an achievement's ledger row points at its unlock. Older rows are matched once by
            // name, timestamp and amount (the engine wrote both with the event's ts and the step's xp).
            let tx = conn.unchecked_transaction()?;
            let has_col: bool =
                tx.query_row("SELECT COUNT(*) FROM pragma_table_info('xp_ledger') WHERE name='unlock_id'", [], |r| r.get(0))?;
            if !has_col {
                tx.execute("ALTER TABLE xp_ledger ADD COLUMN unlock_id INTEGER", [])?;
            }
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_unlocks_name_ts ON unlocks(name, ts);
                 UPDATE xp_ledger SET unlock_id = (
                    SELECT u.id FROM unlocks u
                    WHERE u.name = xp_ledger.reason AND u.ts = xp_ledger.ts AND u.xp = xp_ledger.amount
                    ORDER BY u.id LIMIT 1);
                 DROP INDEX idx_unlocks_name_ts;
                 UPDATE meta SET value='3' WHERE key='schema_version';",
            )?;
            tx.commit()?;
        }
        if version()? == "3" {
            // v4: the quests table (created by `init`).
            conn.execute("UPDATE meta SET value='4' WHERE key='schema_version'", [])?;
        }
        if version()? == "4" {
            // v5: the tallies table (created by `init`). A later migration that rewrites stored
            // events must also `DELETE FROM tallies`, since tallies only read events added since.
            conn.execute("UPDATE meta SET value='5' WHERE key='schema_version'", [])?;
        }
        if version()? == "5" {
            // v6: Claude Code sessions are agent sessions with provider `claude`.
            let tx = conn.unchecked_transaction()?;
            Self::upgrade_claude_sessions(&tx)?;
            tx.execute("UPDATE meta SET value='6' WHERE key='schema_version'", [])?;
            tx.commit()?;
        }
        // A pre-0.20 rpg (an old hook binary, say) can still write the legacy kinds into a v6
        // database: pick those up on every open. Without any this is one indexed lookup.
        let tx = conn.unchecked_transaction()?;
        Self::upgrade_claude_sessions(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Rewrite stored `claude_session_start`/`claude_session_end` events as agent session
    /// events with `data.provider = "claude"` (source `agent`), keeping their ids, timestamps
    /// and derived fields, so the XP, skill XP and unlocks that point at them stay as they are.
    /// Idempotent. Tallies read only events added since they ran, so they restart when any
    /// event changes kind.
    fn upgrade_claude_sessions(conn: &Connection) -> Result<usize> {
        let mut n = 0;
        for (legacy, kind) in crate::event::LEGACY_KINDS {
            n += conn.execute(
                "UPDATE events SET kind=?1, source='agent',
                    data=CASE WHEN json_valid(data) AND json_type(data)='object'
                         THEN json_set(data, '$.provider', ?3) ELSE json_object('provider', ?3) END
                 WHERE kind=?2",
                params![kind.as_str(), legacy, crate::event::CLAUDE],
            )?;
        }
        if n > 0 {
            conn.execute("DELETE FROM tallies", [])?;
        }
        Ok(n)
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Begin an immediate transaction on the shared connection. Every Store
    /// method uses the same connection, so statements issued until
    /// `commit_tx`/`rollback_tx` are part of this transaction. This assumes
    /// single-threaded processing: concurrent callers would interleave into it.
    pub fn begin_tx(&self) -> Result<()> {
        self.conn().execute_batch("BEGIN IMMEDIATE")?;
        Ok(())
    }

    /// Commit the transaction opened by `begin_tx` (same single-thread assumption).
    pub fn commit_tx(&self) -> Result<()> {
        self.conn().execute_batch("COMMIT")?;
        Ok(())
    }

    /// Whether a transaction is open, so writes are cheap until it commits. Outside one, each
    /// write commits on its own (a disk sync).
    pub fn in_tx(&self) -> bool {
        !self.conn().is_autocommit()
    }

    /// Roll back the transaction opened by `begin_tx` (same single-thread assumption).
    pub fn rollback_tx(&self) -> Result<()> {
        self.conn().execute_batch("ROLLBACK")?;
        Ok(())
    }

    /// Run raw SQL; lets tests inject failures.
    #[cfg(test)]
    pub(crate) fn exec_raw(&self, sql: &str) -> Result<()> {
        self.conn().execute_batch(sql)?;
        Ok(())
    }

    /// Returns false if an event with this id already exists.
    pub fn insert_event(&self, e: &Event) -> Result<bool> {
        let n = self.conn().execute(
            "INSERT OR IGNORE INTO events(id, kind, ts, source, repo, backfill, data) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![e.id, e.kind.as_str(), ts_str(e.ts), source_str(e.source), e.repo, e.backfill as i64, e.data.to_string()],
        )?;
        Ok(n > 0)
    }

    /// Count events of `kind` with `from <= ts < to`, excluding `exclude_id`.
    pub fn count_events(&self, kind: EventKind, from: DateTime<Utc>, to: DateTime<Utc>, exclude_id: &str) -> Result<u32> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM events WHERE kind=?1 AND ts>=?2 AND ts<?3 AND id<>?4",
            params![kind.as_str(), ts_str(from), ts_str(to), exclude_id],
            |r| r.get(0),
        )?;
        Ok(n as u32)
    }

    /// Count of non-backfill events of `kind` (backfilled history is not "yours").
    pub fn count_live_events(&self, kind: EventKind) -> Result<u32> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM events WHERE kind=?1 AND backfill=0",
            params![kind.as_str()],
            |r| r.get(0),
        )?;
        Ok(n as u32)
    }

    /// Whether another event of `kind` (optionally in `repo`) exists besides `exclude_id`.
    pub fn has_prior_event(&self, kind: EventKind, repo: Option<RepoScope>, exclude_id: &str) -> Result<bool> {
        // The folder alone is an indexed lookup, and usually enough.
        if let Some(r) = repo.filter(|r| r.github.is_some()) {
            if self.has_prior_event(kind, Some(r.path.into()), exclude_id)? {
                return Ok(true);
            }
        }
        let mut sql = "SELECT 1 FROM events e WHERE e.kind = ? AND e.id <> ?".to_string();
        let mut args = vec![kind.as_str(), exclude_id];
        if let Some(r) = repo {
            sql.push_str(r.sql());
            args.push(r.path);
            args.extend(r.github);
        }
        let found: bool =
            self.conn().query_row(&format!("SELECT EXISTS({sql})"), rusqlite::params_from_iter(args), |r| r.get(0))?;
        Ok(found)
    }

    /// The current launch only. A provider can resume a thread after it has already ended.
    pub(crate) fn agent_starts(&self, provider: &str, session_id: &str, until: DateTime<Utc>) -> Result<Vec<Event>> {
        let sql = format!(
            "SELECT {EVENT_COLS} FROM events e WHERE e.kind IN (?1, ?2)
             AND json_extract(e.data, '$.provider') = ?3 AND json_extract(e.data, '$.session_id') = ?4
             AND e.ts <= ?5 ORDER BY e.ts DESC, e.id DESC"
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![EventKind::AgentSessionStart.as_str(), EventKind::AgentSessionEnd.as_str(), provider, session_id, ts_str(until)],
            event_from_row,
        )?;
        let mut starts = Vec::new();
        for row in rows {
            let ev = row?;
            if ev.kind == EventKind::AgentSessionEnd {
                break;
            }
            starts.push(ev);
        }
        starts.reverse();
        Ok(starts)
    }

    /// Events of the given kinds with `ts >= since`, oldest first (`ts ASC, id ASC`), backfill
    /// included. An empty `kinds` slice yields no events.
    pub fn events_of(&self, kinds: &[EventKind], since: Option<DateTime<Utc>>) -> Result<Vec<Event>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut args: Vec<String> = kinds.iter().map(|k| k.as_str().to_string()).collect();
        let mut sql = format!("SELECT {EVENT_COLS} FROM events e WHERE e.kind IN ({marks})");
        if let Some(t) = since {
            sql.push_str(" AND e.ts >= ?");
            args.push(ts_str(t));
        }
        sql.push_str(" ORDER BY e.ts ASC, e.id ASC");
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Events of the given kinds whose top-level `data[field]` is the string `value`, oldest
    /// first (`events_of` order), backfill included. `field` must be a plain field name (rule
    /// loading checks it). An empty `kinds` slice yields no events.
    pub fn events_with_field(&self, kinds: &[EventKind], field: &str, value: &str) -> Result<Vec<Event>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut args: Vec<String> = kinds.iter().map(|k| k.as_str().to_string()).collect();
        args.push(format!("$.{field}"));
        args.push(value.to_string());
        let sql = format!(
            "SELECT {EVENT_COLS} FROM events e WHERE e.kind IN ({marks}) AND json_extract(e.data, ?) = ?
             ORDER BY e.ts ASC, e.id ASC"
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Up to `limit` events of the given kinds (optionally only in `repo`) that sort strictly
    /// before `before = (ts, id)` in `events_of` order (with `None`, the newest events), newest
    /// first (`ts DESC, id DESC`). Pass the last one returned as the next `before` to page further
    /// back. An empty `kinds` slice yields no events.
    pub fn events_before(
        &self,
        kinds: &[EventKind],
        repo: Option<RepoScope>,
        before: Option<(DateTime<Utc>, &str)>,
        limit: u32,
    ) -> Result<Vec<Event>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut args: Vec<rusqlite::types::Value> = kinds.iter().map(|k| k.as_str().to_string().into()).collect();
        let mut sql = format!("SELECT {EVENT_COLS} FROM events e WHERE e.kind IN ({marks})");
        if let Some(r) = repo {
            sql.push_str(r.sql());
            args.push(r.path.to_string().into());
            args.extend(r.github.map(|g| g.to_string().into()));
        }
        if let Some((ts, id)) = before {
            sql.push_str(" AND (e.ts < ? OR (e.ts = ? AND e.id < ?))");
            args.extend([ts_str(ts).into(), ts_str(ts).into(), id.to_string().into()]);
        }
        sql.push_str(" ORDER BY e.ts DESC, e.id DESC LIMIT ?");
        args.push((limit as i64).into());
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Events of the given kinds with `from <= ts < to`, oldest first (`events_of` order).
    pub fn events_between(&self, kinds: &[EventKind], from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Event>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut args: Vec<String> = kinds.iter().map(|k| k.as_str().to_string()).collect();
        args.extend([ts_str(from), ts_str(to)]);
        let sql = format!(
            "SELECT {EVENT_COLS} FROM events e WHERE e.kind IN ({marks}) AND e.ts >= ? AND e.ts < ?
             ORDER BY e.ts ASC, e.id ASC"
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Events of the given kinds stored after the one with rowid `after`, in storage order, and
    /// the newest rowid in the table, to pass as `after` next time. Events are only ever
    /// inserted (never updated, deleted or vacuumed), so rowids only grow and this sees every
    /// event stored since, whatever its `ts`.
    pub fn events_after(&self, kinds: &[EventKind], after: i64) -> Result<(Vec<Event>, i64)> {
        let conn = self.conn();
        let upto: i64 = conn.query_row("SELECT COALESCE(MAX(rowid), 0) FROM events", [], |r| r.get(0))?;
        if kinds.is_empty() || upto <= after {
            return Ok((Vec::new(), upto));
        }
        let marks = vec!["?"; kinds.len()].join(",");
        let mut args: Vec<rusqlite::types::Value> = kinds.iter().map(|k| k.as_str().to_string().into()).collect();
        args.extend([after.into(), upto.into()]);
        let sql = format!(
            "SELECT {EVENT_COLS} FROM events e WHERE +e.kind IN ({marks}) AND e.rowid > ? AND e.rowid <= ?
             ORDER BY e.rowid"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), event_from_row)?;
        Ok((rows.collect::<rusqlite::Result<Vec<_>>>()?, upto))
    }

    /// A counter's stored running tally: the rowid it has read up to (see `events_after`) and
    /// its state. `key` says what the tally counts, so a changed rule starts a fresh one.
    pub fn tally(&self, rule_id: &str, key: &str) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn()
            .query_row("SELECT upto, state FROM tallies WHERE rule_id=?1 AND key=?2", params![rule_id, key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    pub fn set_tally(&self, rule_id: &str, key: &str, upto: i64, state: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO tallies(rule_id, key, upto, state) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(rule_id, key) DO UPDATE SET upto=excluded.upto, state=excluded.state",
            params![rule_id, key, upto, state],
        )?;
        Ok(())
    }

    /// `unlock_id` is set when the XP is an achievement's reward (see `insert_unlock`).
    pub fn add_xp(&self, event_id: &str, amount: u64, reason: &str, unlock_id: Option<i64>, ts: DateTime<Utc>) -> Result<()> {
        self.conn().execute(
            "INSERT INTO xp_ledger(event_id, amount, reason, ts, unlock_id) VALUES(?1,?2,?3,?4,?5)",
            params![event_id, amount as i64, reason, ts_str(ts), unlock_id],
        )?;
        Ok(())
    }

    /// The exp `event_id` earned under ledger reason `reason`.
    pub fn event_xp(&self, event_id: &str, reason: &str) -> Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(amount),0) FROM xp_ledger WHERE event_id=?1 AND reason=?2",
            params![event_id, reason],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    pub fn total_xp(&self) -> Result<u64> {
        let n: i64 = self.conn().query_row("SELECT COALESCE(SUM(amount),0) FROM xp_ledger", [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    }

    /// Credit `amount` skill XP to `skill_id` (`name` is kept so a removed skill still shows).
    pub fn add_skill_xp(&self, event_id: &str, skill_id: &str, name: &str, amount: u64, ts: DateTime<Utc>) -> Result<()> {
        self.conn().execute(
            "INSERT INTO skill_xp(event_id, skill_id, name, amount, ts) VALUES(?1,?2,?3,?4,?5)",
            params![event_id, skill_id, name, amount as i64, ts_str(ts)],
        )?;
        Ok(())
    }

    pub fn skill_xp(&self, skill_id: &str) -> Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(amount),0) FROM skill_xp WHERE skill_id=?1",
            params![skill_id],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Every skill with XP, biggest first.
    pub fn skill_totals(&self) -> Result<Vec<SkillTotal>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT skill_id,
                    (SELECT name FROM skill_xp n WHERE n.skill_id=s.skill_id ORDER BY n.id DESC LIMIT 1),
                    SUM(amount), MAX(ts)
             FROM skill_xp s GROUP BY skill_id ORDER BY SUM(amount) DESC, skill_id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(SkillTotal {
                skill_id: r.get(0)?,
                name: r.get(1)?,
                xp: r.get::<_, i64>(2)?.max(0) as u64,
                last_at: parse_ts(&r.get::<_, String>(3)?)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Each skill XP award to `skill_id` at or after `since`, oldest first.
    pub fn skill_xp_since(&self, skill_id: &str, since: DateTime<Utc>) -> Result<Vec<(DateTime<Utc>, u64)>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT ts, amount FROM skill_xp WHERE skill_id=?1 AND ts>=?2 ORDER BY ts, id")?;
        let rows = st.query_map(params![skill_id, ts_str(since)], |r| {
            Ok((parse_ts(&r.get::<_, String>(0)?)?, r.get::<_, i64>(1)?.max(0) as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The `data` of every commit event that earned `skill_id` XP.
    pub fn skill_commit_data(&self, skill_id: &str) -> Result<Vec<serde_json::Value>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT data FROM events WHERE kind='commit' AND id IN (SELECT event_id FROM skill_xp WHERE skill_id=?1)",
        )?;
        let rows = st.query_map(params![skill_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for text in rows {
            out.push(serde_json::from_str(&text?)?);
        }
        Ok(out)
    }

    /// The repos `skill_id` earned the most XP in, biggest first (events without a repo are left out).
    pub fn skill_top_repos(&self, skill_id: &str, limit: u32) -> Result<Vec<(String, u64)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT e.repo, SUM(s.amount) FROM skill_xp s JOIN events e ON e.id=s.event_id
             WHERE s.skill_id=?1 AND e.repo IS NOT NULL AND e.repo<>''
             GROUP BY e.repo ORDER BY SUM(s.amount) DESC, e.repo LIMIT ?2",
        )?;
        let rows = st.query_map(params![skill_id, limit], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn record(&self, metric: &str) -> Result<Option<f64>> {
        Ok(self.conn().query_row("SELECT value FROM records WHERE metric=?1", params![metric], |r| r.get(0)).optional()?)
    }

    pub fn set_record(&self, metric: &str, value: f64, ts: DateTime<Utc>) -> Result<()> {
        self.conn().execute(
            "INSERT INTO records(metric, value, ts) VALUES(?1,?2,?3)
             ON CONFLICT(metric) DO UPDATE SET value=excluded.value, ts=excluded.ts",
            params![metric, value, ts_str(ts)],
        )?;
        Ok(())
    }

    pub fn insert_unlock(&self, u: &NewUnlock) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO unlocks(rule_id, name, tier, xp, context, ts) VALUES(?1,?2,?3,?4,?5,?6)",
            params![u.rule_id, u.name, u.tier, u.xp as i64, u.context.to_string(), ts_str(u.ts)],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn set_unlock_flavor(&self, id: i64, text: &str) -> Result<()> {
        self.conn().execute("UPDATE unlocks SET flavor_text=?1 WHERE id=?2", params![text, id])?;
        Ok(())
    }

    pub fn unlock_count(&self, rule_id: &str) -> Result<u32> {
        let n: i64 =
            self.conn().query_row("SELECT COUNT(*) FROM unlocks WHERE rule_id=?1", params![rule_id], |r| r.get(0))?;
        Ok(n as u32)
    }

    /// Whether rule `id` has any stored unlock: `<id>` itself or one of its steps
    /// (`<id>.<tier>`, `<id>.<skill_id>.<tier>`).
    pub fn rule_ever_unlocked(&self, id: &str) -> Result<bool> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM unlocks WHERE rule_id=?1 OR substr(rule_id, 1, length(?1) + 1) = ?1 || '.'",
            params![id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// How many times each stored `rule_id` was unlocked, ordered by `rule_id`.
    pub fn unlock_counts(&self) -> Result<Vec<(String, u32)>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT rule_id, COUNT(*) FROM unlocks GROUP BY rule_id ORDER BY rule_id")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u32)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn last_unlock_at(&self, rule_id: &str) -> Result<Option<DateTime<Utc>>> {
        let s: Option<String> =
            self.conn().query_row("SELECT MAX(ts) FROM unlocks WHERE rule_id=?1", params![rule_id], |r| r.get(0))?;
        Ok(s.map(|s| parse_ts(&s)).transpose()?)
    }

    /// All unlocks, newest first.
    pub fn list_unlocks(&self) -> Result<Vec<UnlockRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, rule_id, name, tier, xp, context, flavor_text, ts FROM unlocks ORDER BY ts DESC, id DESC",
        )?;
        let rows = st.query_map([], |r| {
            Ok(UnlockRow {
                id: r.get(0)?,
                rule_id: r.get(1)?,
                name: r.get(2)?,
                tier: r.get(3)?,
                xp: r.get::<_, i64>(4)?.max(0) as u64,
                context: json_from(&r.get::<_, String>(5)?)?,
                flavor_text: r.get(6)?,
                ts: parse_ts(&r.get::<_, String>(7)?)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Newest-first events with the XP each earned.
    pub fn list_events(&self, kind: Option<EventKind>, limit: u32) -> Result<Vec<EventRow>> {
        self.list_events_where(kind, limit, false)
    }

    /// The newest events that earned any exp.
    pub fn list_xp_events(&self, limit: u32) -> Result<Vec<EventRow>> {
        self.list_events_where(None, limit, true)
    }

    fn list_events_where(&self, kind: Option<EventKind>, limit: u32, xp_only: bool) -> Result<Vec<EventRow>> {
        let conn = self.conn();
        let sql = format!(
            "SELECT {EVENT_COLS}, COALESCE((SELECT SUM(amount) FROM xp_ledger WHERE event_id=e.id),0) AS xp
             FROM events e WHERE (?1 IS NULL OR e.kind=?1) AND (?3 = 0 OR xp > 0)
             ORDER BY e.ts DESC, e.id DESC LIMIT ?2"
        );
        let mut st = conn.prepare(&sql)?;
        let rows = st.query_map(params![kind.map(|k| k.as_str()), limit as i64, xp_only], |r| {
            Ok(EventRow { event: event_from_row(r)?, xp: r.get::<_, i64>(7)?.max(0) as u64, gains: vec![] })
        })?;
        let mut rows: Vec<EventRow> = rows.collect::<rusqlite::Result<_>>()?;
        let mut gains = conn.prepare(
            "SELECT l.reason, l.amount, u.tier
             FROM xp_ledger l LEFT JOIN unlocks u ON u.id = l.unlock_id
             WHERE l.event_id=?1 ORDER BY l.id",
        )?;
        for row in &mut rows {
            let g = gains.query_map(params![row.event.id], |r| {
                Ok(Gain { reason: r.get(0)?, amount: r.get::<_, i64>(1)?.max(0) as u64, tier: r.get(2)? })
            })?;
            row.gains = g.collect::<rusqlite::Result<_>>()?;
        }
        Ok(rows)
    }

    pub fn insert_quest(&self, q: &NewQuest) -> Result<i64> {
        let n = q.steps.as_array().map_or(0, |a| a.len());
        let progress = serde_json::to_string(&vec![0u32; n])?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO quests(quest_id, name, tier, status, trigger_event_id, binding, steps, progress,
                accepted_at, deadline, chain_at_start, multiplier, xp)
             VALUES(?1,?2,?3,'active',?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                q.quest_id, q.name, q.tier, q.trigger_event_id, q.binding.to_string(), q.steps.to_string(), progress,
                ts_str(q.accepted_at), ts_str(q.deadline), q.chain_at_start as i64, q.multiplier, q.xp as i64
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The quest in progress, if any (at most one is expected; the newest wins).
    pub fn active_quest(&self) -> Result<Option<QuestRow>> {
        let sql = format!("SELECT {QUEST_COLS} FROM quests WHERE status='active' ORDER BY id DESC LIMIT 1");
        Ok(self.conn().query_row(&sql, [], quest_from_row).optional()?)
    }

    pub fn set_quest_progress(&self, id: i64, progress: &[u32]) -> Result<()> {
        self.conn().execute(
            "UPDATE quests SET progress=?1 WHERE id=?2",
            params![serde_json::to_string(progress)?, id],
        )?;
        Ok(())
    }

    pub fn resolve_quest(&self, id: i64, status: &str, result_event_id: Option<&str>, ts: DateTime<Utc>) -> Result<()> {
        self.conn().execute(
            "UPDATE quests SET status=?1, result_event_id=?2, resolved_at=?3 WHERE id=?4",
            params![status, result_event_id, ts_str(ts), id],
        )?;
        Ok(())
    }

    /// Resolved quests (completed or failed), newest first.
    pub fn list_quests(&self, limit: u32) -> Result<Vec<QuestRow>> {
        let conn = self.conn();
        let sql = format!(
            "SELECT {QUEST_COLS} FROM quests WHERE status IN ('completed','failed')
             ORDER BY resolved_at DESC, id DESC LIMIT ?1"
        );
        let mut st = conn.prepare(&sql)?;
        let rows = st.query_map(params![limit as i64], quest_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `(quest_id, completed, failed)` per quest with any resolved attempt, ordered by `quest_id`.
    pub fn quest_counts(&self) -> Result<Vec<(String, u32, u32)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT quest_id, SUM(status='completed'), SUM(status='failed') FROM quests
             WHERE status IN ('completed','failed') GROUP BY quest_id ORDER BY quest_id",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)? as u32)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// An event's `data`, if the event is stored and its data parses.
    pub fn event_data(&self, id: &str) -> Result<Option<serde_json::Value>> {
        let text: Option<String> = self.conn().query_row("SELECT data FROM events WHERE id=?1", params![id], |r| r.get(0)).optional()?;
        Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn().query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO meta(key, value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn ev(id: &str, kind: EventKind, ts: DateTime<Utc>) -> Event {
        Event { id: id.into(), kind, ts, source: Source::Git, repo: Some("r".into()), backfill: false, data: serde_json::json!({}) }
    }

    #[test]
    fn v1_database_gets_repos_normalized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        {
            let s = Store::open(&path).unwrap();
            let mut a = ev("a", EventKind::Commit, Utc::now());
            a.repo = Some(r"c:\work\rpg".into());
            let mut b = ev("b", EventKind::Commit, Utc::now());
            b.repo = Some("octo/widgets".into());
            s.insert_event(&a).unwrap();
            s.insert_event(&b).unwrap();
            s.meta_set("schema_version", "1").unwrap();
        }
        let s = Store::open(&path).unwrap();
        let repos: Vec<_> = s.list_events(None, 10).unwrap().into_iter().map(|r| r.event.repo.unwrap()).collect();
        assert!(repos.contains(&"C:/work/rpg".to_string()), "{repos:?}");
        assert!(repos.contains(&"octo/widgets".to_string()), "{repos:?}");
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
    }

    #[test]
    fn count_live_events_skips_backfill_and_other_kinds() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        s.insert_event(&ev("a", EventKind::PrMerged, now)).unwrap();
        s.insert_event(&ev("b", EventKind::PrMerged, now)).unwrap();
        let mut old = ev("c", EventKind::PrMerged, now);
        old.backfill = true;
        s.insert_event(&old).unwrap();
        s.insert_event(&ev("d", EventKind::Commit, now)).unwrap();
        assert_eq!(s.count_live_events(EventKind::PrMerged).unwrap(), 2);
        assert_eq!(s.count_live_events(EventKind::ReviewSubmitted).unwrap(), 0);
    }

    #[test]
    fn unlock_counts_per_rule_id() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.unlock_counts().unwrap().is_empty());
        for id in ["b", "a.silver", "b", "a.bronze"] {
            let u = NewUnlock { rule_id: id.into(), name: id.into(), tier: "bronze".into(), xp: 0, context: serde_json::json!({}), ts: Utc::now() };
            s.insert_unlock(&u).unwrap();
        }
        let want: Vec<(String, u32)> = vec![("a.bronze".into(), 1), ("a.silver".into(), 1), ("b".into(), 2)];
        assert_eq!(s.unlock_counts().unwrap(), want);
    }

    #[test]
    fn rule_ever_unlocked_matches_id_and_steps_only() {
        let s = Store::open_in_memory().unwrap();
        assert!(!s.rule_ever_unlocked("lad").unwrap());
        for id in ["lad_x", "ladder.bronze", "sm.rust.bronze"] {
            s.insert_unlock(&nu(id, Utc::now())).unwrap();
        }
        assert!(!s.rule_ever_unlocked("lad").unwrap(), "prefixes of other ids don't count");
        assert!(s.rule_ever_unlocked("ladder").unwrap());
        assert!(s.rule_ever_unlocked("sm").unwrap());
        assert!(s.rule_ever_unlocked("lad_x").unwrap());
    }

    #[test]
    fn duplicate_event_rejected() {
        let s = Store::open_in_memory().unwrap();
        let e = ev("a", EventKind::Commit, Utc::now());
        assert!(s.insert_event(&e).unwrap());
        assert!(!s.insert_event(&e).unwrap());
    }

    #[test]
    fn count_events_excludes_self_and_respects_window() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        for (i, off) in [0i64, 10, 20, 300].iter().enumerate() {
            s.insert_event(&ev(&format!("e{i}"), EventKind::Commit, now - Duration::minutes(*off))).unwrap();
        }
        s.insert_event(&ev("p", EventKind::Push, now)).unwrap();
        let n = s.count_events(EventKind::Commit, now - Duration::minutes(60), now + Duration::seconds(1), "e0").unwrap();
        assert_eq!(n, 2);
    }

    fn nu(rule: &str, ts: DateTime<Utc>) -> NewUnlock {
        NewUnlock { rule_id: rule.into(), name: "N".into(), tier: "gold".into(), xp: 5, context: serde_json::json!({"a":1}), ts }
    }

    #[test]
    fn unlock_count_and_last_at() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.unlock_count("r1").unwrap(), 0);
        assert!(s.last_unlock_at("r1").unwrap().is_none());
        let t1 = Utc::now() - Duration::hours(2);
        let t2 = Utc::now();
        s.insert_unlock(&nu("r1", t1)).unwrap();
        s.insert_unlock(&nu("r1", t2)).unwrap();
        assert_eq!(s.unlock_count("r1").unwrap(), 2);
        assert_eq!(s.last_unlock_at("r1").unwrap().unwrap().timestamp_millis(), t2.timestamp_millis());
    }

    #[test]
    fn skill_xp_totals() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        assert_eq!(s.skill_xp("rust").unwrap(), 0);
        assert!(s.skill_totals().unwrap().is_empty());
        s.add_skill_xp("e1", "rust", "Rust", 10, now).unwrap();
        s.add_skill_xp("e2", "rust", "Rustacean", 10, now).unwrap();
        s.add_skill_xp("e2", "docs", "Scribe", 30, now).unwrap();
        assert_eq!(s.skill_xp("rust").unwrap(), 20);
        let t = s.skill_totals().unwrap();
        let t: Vec<_> = t.iter().map(|s| (s.skill_id.as_str(), s.name.as_str(), s.xp)).collect();
        assert_eq!(t, vec![("docs", "Scribe", 30), ("rust", "Rustacean", 20)]);
        assert_eq!(s.total_xp().unwrap(), 0, "skill xp is separate from character xp");
    }

    #[test]
    fn records_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.record("m").unwrap(), None);
        s.set_record("m", 3.5, Utc::now()).unwrap();
        s.set_record("m", 7.0, Utc::now()).unwrap();
        assert_eq!(s.record("m").unwrap(), Some(7.0));
    }

    #[test]
    fn skill_history_and_top_repos() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        for (id, repo, days) in [("a", Some("r1"), 30), ("b", Some("r2"), 2), ("c", Some("r2"), 1), ("d", None, 0)] {
            let mut e = ev(id, EventKind::Commit, now - Duration::days(days));
            e.repo = repo.map(Into::into);
            s.insert_event(&e).unwrap();
            s.add_skill_xp(id, "rust", "Rust", 10, e.ts).unwrap();
        }
        s.add_skill_xp("a", "docs", "Docs", 99, now).unwrap();
        let since = s.skill_xp_since("rust", now - Duration::days(7)).unwrap();
        assert_eq!(since.iter().map(|(_, a)| *a).collect::<Vec<_>>(), vec![10, 10, 10], "only the last week, this skill");
        assert!(since.windows(2).all(|w| w[0].0 <= w[1].0), "oldest first");
        assert_eq!(s.skill_top_repos("rust", 5).unwrap(), vec![("r2".into(), 20), ("r1".into(), 10)]);
        assert_eq!(s.skill_top_repos("rust", 1).unwrap().len(), 1);
        assert!(s.skill_top_repos("nope", 5).unwrap().is_empty());
        assert_eq!(s.skill_commit_data("rust").unwrap().len(), 4);
        let mut push = ev("p", EventKind::Push, now);
        push.data = serde_json::json!({ "files": [] });
        s.insert_event(&push).unwrap();
        s.add_skill_xp("p", "rust", "Rust", 10, now).unwrap();
        s.add_skill_xp("a", "rust", "Rust", 10, now).unwrap();
        assert_eq!(s.skill_commit_data("rust").unwrap().len(), 4, "commits only, each once");
        assert!(s.skill_commit_data("nope").unwrap().is_empty());
    }

    #[test]
    fn events_before_pages_backwards() {
        let s = Store::open_in_memory().unwrap();
        let t0 = Utc::now() - Duration::days(1);
        let at = |m: i64| t0 + Duration::minutes(m);
        for (id, m, repo) in [("a", 0, "r"), ("b", 1, "x"), ("c", 2, "r"), ("d2", 3, "r"), ("d1", 3, "r"), ("e", 4, "r")] {
            let mut e = ev(id, EventKind::Commit, at(m));
            e.repo = Some(repo.into());
            s.insert_event(&e).unwrap();
        }
        s.insert_event(&ev("p", EventKind::Push, at(2))).unwrap();
        let ids = |v: Vec<Event>| v.into_iter().map(|e| e.id).collect::<Vec<_>>();
        // Strictly before (ts, id) = (3, "d2"), newest first, ties broken by id descending.
        assert_eq!(ids(s.events_before(&[EventKind::Commit], None, Some((at(3), "d2")), 10).unwrap()), ["d1", "c", "b", "a"]);
        assert_eq!(ids(s.events_before(&[EventKind::Commit], None, Some((at(3), "d2")), 2).unwrap()), ["d1", "c"], "limit");
        assert_eq!(ids(s.events_before(&[EventKind::Commit], Some("r".into()), Some((at(3), "d2")), 10).unwrap()), ["d1", "c", "a"]);
        assert_eq!(ids(s.events_before(&[EventKind::Commit], None, Some((at(0), "a")), 10).unwrap()), Vec::<String>::new());
        assert_eq!(ids(s.events_before(&[EventKind::Commit], None, None, 2).unwrap()), ["e", "d2"], "newest");
        assert_eq!(ids(s.events_before(&[EventKind::Commit, EventKind::Push], None, Some((at(3), "d1")), 2).unwrap()), ["p", "c"], "kinds");
    }

    #[test]
    fn events_of_filters_and_orders() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        s.insert_event(&ev("b", EventKind::Commit, now)).unwrap();
        s.insert_event(&ev("a", EventKind::Commit, now)).unwrap();
        s.insert_event(&ev("old", EventKind::Commit, now - chrono::Duration::days(2))).unwrap();
        s.insert_event(&ev("s", EventKind::AgentSessionStart, now)).unwrap();
        let all = s.events_of(&[EventKind::Commit], None).unwrap();
        assert_eq!(all.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["old", "a", "b"]);
        let recent = s.events_of(&[EventKind::Commit], Some(now)).unwrap();
        assert_eq!(recent.len(), 2);
        assert!(s.events_of(&[], None).unwrap().is_empty());
    }

    #[test]
    fn events_between_is_half_open() {
        let s = Store::open_in_memory().unwrap();
        let t0 = Utc::now() - Duration::days(1);
        for (id, m) in [("a", 0), ("b", 1), ("c", 2)] {
            s.insert_event(&ev(id, EventKind::Commit, t0 + Duration::minutes(m))).unwrap();
        }
        s.insert_event(&ev("p", EventKind::Push, t0 + Duration::minutes(1))).unwrap();
        let got = s.events_between(&[EventKind::Commit], t0, t0 + Duration::minutes(2)).unwrap();
        assert_eq!(got.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(s.events_between(&[], t0, t0 + Duration::days(1)).unwrap().is_empty());
    }

    #[test]
    fn events_after_reads_in_storage_order_and_tallies_round_trip() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.events_after(&[EventKind::Commit], 0).unwrap().1, 0, "empty table");
        let now = Utc::now();
        s.insert_event(&ev("new", EventKind::Commit, now)).unwrap();
        s.insert_event(&ev("p", EventKind::Push, now)).unwrap();
        // Stored later with an older ts (like backfill): still after, by storage order.
        s.insert_event(&ev("old", EventKind::Commit, now - Duration::days(9))).unwrap();
        let ids = |v: &[Event]| v.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        let (all, upto) = s.events_after(&[EventKind::Commit], 0).unwrap();
        assert_eq!((ids(&all), upto), (vec!["new".to_string(), "old".to_string()], 3));
        let (rest, _) = s.events_after(&[EventKind::Commit], 1).unwrap();
        assert_eq!(ids(&rest), ["old"]);
        let (none, upto) = s.events_after(&[EventKind::Commit], 3).unwrap();
        assert!(none.is_empty() && upto == 3);

        assert_eq!(s.tally("r", "k").unwrap(), None);
        s.set_tally("r", "k", 2, "{}").unwrap();
        s.set_tally("r", "k", 3, "{\"count\":1}").unwrap();
        s.set_tally("r", "other", 1, "x").unwrap();
        assert_eq!(s.tally("r", "k").unwrap(), Some((3, "{\"count\":1}".to_string())));
        assert_eq!(s.tally("r", "other").unwrap(), Some((1, "x".to_string())));
    }

    #[test]
    fn in_tx_tracks_begin_and_commit() {
        let s = Store::open_in_memory().unwrap();
        assert!(!s.in_tx());
        s.begin_tx().unwrap();
        assert!(s.in_tx());
        s.commit_tx().unwrap();
        assert!(!s.in_tx());
    }

    #[test]
    fn xp_events_and_lookups() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        s.insert_event(&ev("s1", EventKind::AgentSessionStart, now)).unwrap();
        s.insert_event(&ev("c1", EventKind::Commit, now)).unwrap();
        s.add_xp("c1", 10, "commit", None, now).unwrap();
        s.add_xp("c1", 5, "bonus", None, now).unwrap();
        assert_eq!(s.total_xp().unwrap(), 15);
        assert!(s.has_prior_event(EventKind::Commit, Some("r".into()), "other").unwrap());
        assert!(!s.has_prior_event(EventKind::Commit, Some("r".into()), "c1").unwrap());
        assert!(!s.has_prior_event(EventKind::Commit, Some("x".into()), "other").unwrap());
        assert!(s.has_prior_event(EventKind::Commit, None, "other").unwrap());
        assert!(!s.has_prior_event(EventKind::Commit, None, "c1").unwrap());
        let rows = s.list_events(Some(EventKind::Commit), 10).unwrap();
        assert_eq!((rows.len(), rows[0].xp), (1, 15));
        assert_eq!(rows[0].gains.iter().map(|g| g.amount).sum::<u64>(), 15);
        assert_eq!(s.list_events(None, 10).unwrap().len(), 2);
        let xp_ids: Vec<_> = s.list_xp_events(10).unwrap().into_iter().map(|r| r.event.id).collect();
        assert_eq!(xp_ids, ["c1"]);
        s.meta_set("k", "v").unwrap();
        assert_eq!(s.meta_get("k").unwrap().as_deref(), Some("v"));
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
        let id = s.insert_unlock(&nu("r1", now)).unwrap();
        s.set_unlock_flavor(id, "hi").unwrap();
        let u = s.list_unlocks().unwrap();
        assert_eq!(u[0].flavor_text.as_deref(), Some("hi"));
    }

    fn unlock(s: &Store, name: &str, tier: &str, xp: u64, ts: DateTime<Utc>) -> i64 {
        s.insert_unlock(&NewUnlock { rule_id: name.into(), name: name.into(), tier: tier.into(), xp,
            context: serde_json::json!({}), ts }).unwrap()
    }

    #[test]
    fn gains_carry_unlock_tier() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        s.insert_event(&ev("c1", EventKind::Commit, now)).unwrap();
        s.add_xp("c1", 10, "commit", None, now).unwrap();
        let id = unlock(&s, "Hat Trick", "silver", 50, now);
        s.add_xp("c1", 50, "Hat Trick", Some(id), now).unwrap();
        let g = &s.list_events(None, 10).unwrap()[0].gains;
        assert_eq!((g[0].reason.as_str(), g[0].tier.as_deref()), ("commit", None));
        assert_eq!((g[1].reason.as_str(), g[1].amount, g[1].tier.as_deref()), ("Hat Trick", 50, Some("silver")));
    }

    #[test]
    fn same_named_unlocks_on_one_event_keep_their_own_tiers() {
        // Two rules sharing a name, both firing on one event: matching by name and time can't tell them apart.
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        s.insert_event(&ev("c1", EventKind::Commit, now)).unwrap();
        let a = unlock(&s, "Twin", "bronze", 50, now);
        let b = unlock(&s, "Twin", "gold", 50, now);
        s.add_xp("c1", 50, "Twin", Some(a), now).unwrap();
        s.add_xp("c1", 50, "Twin", Some(b), now).unwrap();
        let tiers: Vec<_> = s.list_events(None, 10).unwrap()[0].gains.iter().map(|g| g.tier.clone()).collect();
        assert_eq!(tiers, [Some("bronze".to_string()), Some("gold".to_string())]);
    }

    #[test]
    fn v2_database_gets_ledger_unlock_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        let now = Utc::now();
        let (t, old) = (ts_str(now), ts_str(now - Duration::days(1)));
        {
            // The v2 shape of the two tables involved: no xp_ledger.unlock_id yet.
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE xp_ledger(id INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL,
                    amount INTEGER NOT NULL, reason TEXT NOT NULL, ts TEXT NOT NULL);
                 CREATE TABLE unlocks(id INTEGER PRIMARY KEY AUTOINCREMENT, rule_id TEXT NOT NULL, name TEXT NOT NULL,
                    tier TEXT NOT NULL, xp INTEGER NOT NULL, context TEXT NOT NULL, flavor_text TEXT, ts TEXT NOT NULL);
                 CREATE INDEX idx_unlocks_name_ts ON unlocks(name, ts);
                 CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES('schema_version', '2');",
            )
            .unwrap();
            c.execute("INSERT INTO unlocks(rule_id, name, tier, xp, context, ts) VALUES('h','Hat Trick','silver',50,'{}',?1)", [&t]).unwrap();
            c.execute("INSERT INTO unlocks(rule_id, name, tier, xp, context, ts) VALUES('h','Hat Trick','gold',50,'{}',?1)", [&old]).unwrap();
            c.execute("INSERT INTO xp_ledger(event_id, amount, reason, ts) VALUES('c1',10,'commit',?1)", [&t]).unwrap();
            c.execute("INSERT INTO xp_ledger(event_id, amount, reason, ts) VALUES('c1',50,'Hat Trick',?1)", [&t]).unwrap();
        }
        let s = Store::open(&path).unwrap();
        s.insert_event(&ev("c1", EventKind::Commit, now)).unwrap();
        let g = &s.list_events(None, 10).unwrap()[0].gains;
        assert_eq!((g[0].tier.as_deref(), g[1].tier.as_deref()), (None, Some("silver")));
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
        let idx: i64 = s.conn().query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='idx_unlocks_name_ts'", [], |r| r.get(0)).unwrap();
        assert_eq!(idx, 0, "the name/ts index is only needed for the one-time backfill");
    }

    /// A v5 database holding Claude sessions under the legacy kinds, with the XP, skill XP,
    /// unlock and tally they earned.
    fn v5_with_claude_sessions(path: &Path) {
        let s = Store::open(path).unwrap();
        let (t, t_end) = (ts_str(Utc::now() - Duration::hours(4)), ts_str(Utc::now() - Duration::hours(1)));
        s.exec_raw(&format!(
            "INSERT INTO events(id, kind, ts, source, repo, backfill, data) VALUES
                ('s1', 'claude_session_start', '{t}', 'claude', 'C:/w', 0, '{{\"session_id\":\"a\",\"cwd\":\"C:/w\",\"open_sessions\":1}}'),
                ('e1', 'claude_session_end', '{t_end}', 'claude', 'C:/w', 0, '{{\"session_id\":\"a\",\"session_minutes\":200.0,\"resumed\":false}}'),
                ('e0', 'claude_session_end', '{t}', 'claude', NULL, 0, '{{\"session_id\":\"orphan\"}}'),
                ('c1', 'commit', '{t}', 'git', 'C:/w', 0, '{{}}');
             UPDATE meta SET value='5' WHERE key='schema_version';"
        ))
        .unwrap();
        s.add_xp("e1", 15, "Claude session", None, Utc::now()).unwrap();
        let unlock = s
            .insert_unlock(&NewUnlock { rule_id: "marathon".into(), name: "Marathon".into(), tier: "silver".into(), xp: 50,
                context: serde_json::json!({}), ts: Utc::now() })
            .unwrap();
        s.add_xp("e1", 50, "Marathon", Some(unlock), Utc::now()).unwrap();
        s.add_skill_xp("e1", "claude", "Claude Whispering", 10, Utc::now()).unwrap();
        s.set_tally("claudes_favorite", "k", 4, "{\"count\":1}").unwrap();
    }

    fn events_table(s: &Store) -> Vec<(String, String, String, String)> {
        let c = s.conn();
        let mut st = c.prepare("SELECT id, kind, source, data FROM events ORDER BY id").unwrap();
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn v5_claude_sessions_become_agent_sessions_and_keep_what_they_earned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        v5_with_claude_sessions(&path);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
        let rows = s.list_events(None, 10).unwrap();
        let by_id = |id: &str| rows.iter().find(|r| r.event.id == id).unwrap();
        let (start, end) = (&by_id("s1").event, &by_id("e1").event);
        assert_eq!((start.kind, start.source), (EventKind::AgentSessionStart, Source::Agent));
        assert_eq!((end.kind, end.source), (EventKind::AgentSessionEnd, Source::Agent));
        assert_eq!(start.data["provider"], "claude");
        assert_eq!(start.data["open_sessions"], 1, "derived fields are kept");
        assert_eq!(end.data["session_minutes"], 200.0);
        assert_eq!(by_id("e0").event.data["provider"], "claude", "a stored end without a start stays");
        assert_eq!(by_id("c1").event.kind, EventKind::Commit);
        assert_eq!(by_id("e1").xp, 65);
        assert_eq!(s.total_xp().unwrap(), 65);
        assert_eq!(s.skill_totals().unwrap()[0].xp, 10);
        assert_eq!(s.unlock_count("marathon").unwrap(), 1);
        assert_eq!(s.count_live_events(EventKind::AgentSessionEnd).unwrap(), 2);
        assert_eq!(s.agent_starts("claude", "a", Utc::now()).unwrap().len(), 0, "the session has ended");
        assert_eq!(s.tally("claudes_favorite", "k").unwrap(), None, "tallies recount the rewritten events");
    }

    #[test]
    fn claude_session_migration_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        v5_with_claude_sessions(&path);
        let first = {
            let s = Store::open(&path).unwrap();
            s.set_tally("r", "k", 9, "{}").unwrap();
            (events_table(&s), s.total_xp().unwrap())
        };
        // Running it again (as a forced v5) or reopening changes nothing, tallies included.
        let s = Store::open(&path).unwrap();
        assert_eq!((events_table(&s), s.total_xp().unwrap()), first);
        s.meta_set("schema_version", "5").unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!((events_table(&s), s.total_xp().unwrap()), first);
        assert_eq!(s.tally("r", "k").unwrap(), Some((9, "{}".to_string())));
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
    }

    #[test]
    fn legacy_rows_written_after_the_migration_are_picked_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        drop(Store::open(&path).unwrap());
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "INSERT INTO events VALUES('x', 'claude_session_start', '2026-01-01T00:00:00.000Z', 'claude', NULL, 0, '{\"session_id\":\"s\"}')",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let e = &s.list_events(None, 1).unwrap()[0].event;
        assert_eq!((e.kind, e.data["provider"].as_str()), (EventKind::AgentSessionStart, Some("claude")));
    }

    fn nq(quest_id: &str, now: DateTime<Utc>) -> NewQuest {
        NewQuest {
            quest_id: quest_id.into(), name: "Q".into(), tier: "silver".into(), trigger_event_id: "t1".into(),
            binding: serde_json::json!({"repo": "r"}), steps: serde_json::json!([{"n": 1}, {"n": 2}]),
            accepted_at: now, deadline: now + Duration::hours(1), chain_at_start: 2, multiplier: 1.5, xp: 100,
        }
    }

    #[test]
    fn quest_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        assert!(s.active_quest().unwrap().is_none());
        let id = s.insert_quest(&nq("q1", now)).unwrap();
        let q = s.active_quest().unwrap().unwrap();
        assert_eq!((q.id, q.status.as_str(), q.progress.clone()), (id, "active", vec![0, 0]));
        assert_eq!((q.quest_id.as_str(), q.chain_at_start, q.multiplier, q.xp), ("q1", 2, 1.5, 100));
        assert_eq!(q.binding, serde_json::json!({"repo": "r"}));
        assert!(q.resolved_at.is_none() && q.result_event_id.is_none());
        s.set_quest_progress(id, &[1, 0]).unwrap();
        assert_eq!(s.active_quest().unwrap().unwrap().progress, vec![1, 0]);
        s.resolve_quest(id, "completed", Some("e9"), now).unwrap();
        assert!(s.active_quest().unwrap().is_none());
        let l = s.list_quests(10).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].status.as_str(), l[0].result_event_id.as_deref()), ("completed", Some("e9")));
        assert_eq!(l[0].resolved_at, Some(parse_ts(&ts_str(now)).unwrap()));
    }

    #[test]
    fn cancelled_quests_not_listed() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        let id = s.insert_quest(&nq("q1", now)).unwrap();
        s.resolve_quest(id, "cancelled", None, now).unwrap();
        assert!(s.list_quests(10).unwrap().is_empty());
        assert!(s.active_quest().unwrap().is_none());
    }

    #[test]
    fn quest_counts_by_status() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        for (q, st) in [("a", "completed"), ("a", "failed"), ("a", "completed"), ("b", "failed"), ("c", "cancelled")] {
            let id = s.insert_quest(&nq(q, now)).unwrap();
            s.resolve_quest(id, st, None, now).unwrap();
        }
        s.insert_quest(&nq("d", now)).unwrap();
        assert_eq!(s.quest_counts().unwrap(), vec![("a".to_string(), 2, 1), ("b".to_string(), 0, 1)]);
    }

    #[test]
    fn list_quests_newest_first_and_limited() {
        let s = Store::open_in_memory().unwrap();
        let now = Utc::now();
        for (q, d) in [("old", 2), ("new", 0), ("mid", 1)] {
            let id = s.insert_quest(&nq(q, now)).unwrap();
            s.resolve_quest(id, "failed", None, now - Duration::days(d)).unwrap();
        }
        let l: Vec<_> = s.list_quests(2).unwrap().into_iter().map(|q| q.quest_id).collect();
        assert_eq!(l, ["new", "mid"]);
    }

    #[test]
    fn migrates_v3_to_v4() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES('schema_version', '3');",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
        assert!(s.active_quest().unwrap().is_none());
    }
}
