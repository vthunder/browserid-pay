//! The adjudicator's own table (SQLite): one row per agreement it holds
//! something for, and the private material it was sent.
//!
//! Nothing here is authority. What decides a case is on the record; this
//! table only remembers what the record cannot hold (the opened terms and
//! contents) and what this service has already done (posted `opened`, got a
//! ruling from the model, posted it, told the paymaster).

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Cases(Arc<Mutex<Connection>>);

#[derive(Debug, Clone)]
pub struct Case {
    pub id: String,
    /// `idle` (nothing opened yet), `open` (it wrote `opened`), `ruled` (it
    /// wrote `ruling`).
    pub state: String,
    /// The terms it was sent, once they matched the proposal's commitment
    /// (for a public proposal, the proposal's own terms, kept at opening).
    pub terms: Option<Value>,
    /// The paymaster the proposal names, kept at opening so the timer can
    /// tell it about the ruling.
    pub paymaster: Option<String>,
    /// When (this service's clock) it last posted `opened` / `ruling`. Only
    /// used to post again if the write never shows up on the record.
    pub opened_posted_at: Option<i64>,
    pub ruling_posted_at: Option<i64>,
    pub ruling: Option<Value>,
    /// The paymaster answered the look call that followed the ruling.
    pub told_paymaster: bool,
    /// The last failure to rule (kept for the operator), how many there
    /// have been, and when (this service's clock) to try again.
    #[cfg_attr(not(test), allow(dead_code))]
    pub error: Option<String>,
    pub failures: i64,
    pub retry_at: i64,
}

impl Case {
    /// The state as callers are told it: `none` | `waiting` (has the terms,
    /// cannot open yet) | `open` | `ruled`.
    pub fn reported(&self) -> &'static str {
        match self.state.as_str() {
            "ruled" => "ruled",
            "open" => "open",
            _ if self.terms.is_some() => "waiting",
            _ => "none",
        }
    }
}

/// One opened content: what was sent, its hash, and the evidence entries
/// whose commitment it matched when it arrived.
#[derive(Debug, Clone)]
pub struct Material {
    pub hash: String,
    pub content: Value,
    /// Kept for the operator; a ruling matches contents to entries again,
    /// by hash, against the record as it then stands.
    #[cfg_attr(not(test), allow(dead_code))]
    pub evidence_ids: Vec<String>,
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Cases {
    pub fn open(path: &str) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS case_files (
               id TEXT PRIMARY KEY,
               state TEXT NOT NULL DEFAULT 'idle',
               terms TEXT,
               paymaster TEXT,
               opened_posted_at INTEGER,
               ruling_posted_at INTEGER,
               ruling TEXT,
               submission TEXT,
               told_paymaster INTEGER NOT NULL DEFAULT 0,
               tell_tries INTEGER NOT NULL DEFAULT 0,
               error TEXT,
               failures INTEGER NOT NULL DEFAULT 0,
               retry_at INTEGER NOT NULL DEFAULT 0,
               created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS material (
               agreement TEXT NOT NULL,
               hash TEXT NOT NULL,
               content TEXT NOT NULL,
               evidence_ids TEXT NOT NULL,
               received_at INTEGER NOT NULL,
               PRIMARY KEY (agreement, hash)
             );",
        )?;
        Ok(Self(Arc::new(Mutex::new(c))))
    }

    const COLS: &'static str =
        "id, state, terms, paymaster, opened_posted_at, ruling_posted_at, ruling, told_paymaster, error, failures, retry_at";

    fn row(r: &rusqlite::Row) -> rusqlite::Result<Case> {
        let j = |i: usize| -> rusqlite::Result<Option<Value>> {
            let s: Option<String> = r.get(i)?;
            Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
        };
        Ok(Case {
            id: r.get(0)?,
            state: r.get(1)?,
            terms: j(2)?,
            paymaster: r.get(3)?,
            opened_posted_at: r.get(4)?,
            ruling_posted_at: r.get(5)?,
            ruling: j(6)?,
            told_paymaster: r.get::<_, i64>(7)? != 0,
            error: r.get(8)?,
            failures: r.get(9)?,
            retry_at: r.get(10)?,
        })
    }

    pub fn get(&self, id: &str) -> Result<Option<Case>> {
        let c = self.0.lock().unwrap();
        Ok(c.query_row(&format!("SELECT {} FROM case_files WHERE id=?1", Self::COLS), params![id], Self::row).optional()?)
    }

    fn ensure(c: &Connection, id: &str) -> Result<()> {
        c.execute("INSERT OR IGNORE INTO case_files(id, created_at, updated_at) VALUES(?1, ?2, ?2)", params![id, now()])?;
        Ok(())
    }

    /// Keep terms that matched the proposal's commitment.
    pub fn keep_terms(&self, id: &str, terms: &Value) -> Result<()> {
        let c = self.0.lock().unwrap();
        Self::ensure(&c, id)?;
        c.execute("UPDATE case_files SET terms=?2, updated_at=?3 WHERE id=?1", params![id, terms.to_string(), now()])?;
        Ok(())
    }

    /// Keep a content that matched the commitment on `evidence_ids`.
    pub fn keep_material(&self, id: &str, hash: &str, content: &Value, evidence_ids: &[String]) -> Result<()> {
        let c = self.0.lock().unwrap();
        Self::ensure(&c, id)?;
        c.execute(
            "INSERT INTO material(agreement, hash, content, evidence_ids, received_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(agreement, hash) DO UPDATE SET evidence_ids=excluded.evidence_ids",
            params![id, hash, content.to_string(), serde_json::to_string(evidence_ids)?, now()],
        )?;
        Ok(())
    }

    pub fn material(&self, id: &str) -> Result<Vec<Material>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare("SELECT hash, content, evidence_ids FROM material WHERE agreement=?1 ORDER BY rowid")?;
        let v = st
            .query_map(params![id], |r| {
                let content: String = r.get(1)?;
                let ids: String = r.get(2)?;
                Ok(Material {
                    hash: r.get(0)?,
                    content: serde_json::from_str(&content).unwrap_or(Value::Null),
                    evidence_ids: serde_json::from_str(&ids).unwrap_or_default(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    }

    /// The case is open. `posted_at` is set when `opened` was just posted.
    pub fn opened(&self, id: &str, terms: &Value, paymaster: &str, posted_at: Option<i64>) -> Result<()> {
        let c = self.0.lock().unwrap();
        Self::ensure(&c, id)?;
        c.execute(
            "UPDATE case_files SET state='open', terms=?2, paymaster=?3, opened_posted_at=COALESCE(?4, opened_posted_at), updated_at=?5
             WHERE id=?1 AND state<>'ruled'",
            params![id, terms.to_string(), paymaster, posted_at, now()],
        )?;
        Ok(())
    }

    /// Another adjudicator was named in this one's place: the case is no
    /// longer its to rule.
    pub fn set_aside(&self, id: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute("UPDATE case_files SET state='idle', updated_at=?2 WHERE id=?1 AND state='open'", params![id, now()])?;
        Ok(())
    }

    /// Keep the ruling before it is posted, so a failed write is retried with
    /// the same ruling instead of asking the model again.
    pub fn keep_ruling(&self, id: &str, ruling: &Value) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute("UPDATE case_files SET ruling=?2, updated_at=?3 WHERE id=?1", params![id, ruling.to_string(), now()])?;
        Ok(())
    }

    /// The ruling was posted.
    pub fn ruled(&self, id: &str, submission: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute(
            "UPDATE case_files SET state='ruled', submission=?2, ruling_posted_at=?3, error=NULL, updated_at=?3 WHERE id=?1",
            params![id, submission, now()],
        )?;
        Ok(())
    }

    /// Ruling failed: remember why and wait before trying again (a minute,
    /// doubling, at most an hour), so a case that keeps failing does not call
    /// the model on every look.
    pub fn failed(&self, id: &str, error: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        let failures: i64 = c.query_row("SELECT failures FROM case_files WHERE id=?1", params![id], |r| r.get(0)).optional()?.unwrap_or(0);
        let wait = (60i64 << failures.min(6)).min(3600);
        c.execute(
            "UPDATE case_files SET error=?2, failures=failures+1, retry_at=?3, updated_at=?4 WHERE id=?1",
            params![id, error, now() + wait, now()],
        )?;
        Ok(())
    }

    pub fn told_paymaster(&self, id: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute("UPDATE case_files SET told_paymaster=1, updated_at=?2 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    /// Open cases: what the timer rechecks.
    pub fn open_ids(&self) -> Result<Vec<String>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare("SELECT id FROM case_files WHERE state='open' ORDER BY created_at")?;
        let v = st.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(v)
    }

    /// Ruled cases whose paymaster has not yet answered a look call, counting
    /// this as one more try. A case drops out after `max_tries`: the parties
    /// can always tell the paymaster to look themselves.
    pub fn untold(&self, max_tries: i64) -> Result<Vec<Case>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare(&format!("SELECT {} FROM case_files WHERE state='ruled' AND told_paymaster=0 AND tell_tries<?1", Self::COLS))?;
        let v = st.query_map(params![max_tries], Self::row)?.collect::<Result<Vec<_>, _>>()?;
        c.execute("UPDATE case_files SET tell_tries=tell_tries+1 WHERE state='ruled' AND told_paymaster=0 AND tell_tries<?1", params![max_tries])?;
        Ok(v)
    }

    /// The ruling was posted again (the first write never showed up).
    pub fn ruling_reposted(&self, id: &str, submission: &str) -> Result<()> {
        let c = self.0.lock().unwrap();
        c.execute("UPDATE case_files SET submission=?2, ruling_posted_at=?3 WHERE id=?1", params![id, submission, now()])?;
        Ok(())
    }

    /// (cases opened, cases ruled).
    pub fn count(&self) -> Result<(i64, i64)> {
        let c = self.0.lock().unwrap();
        let total: i64 = c.query_row("SELECT COUNT(*) FROM case_files WHERE state IN ('open','ruled')", [], |r| r.get(0))?;
        let ruled: i64 = c.query_row("SELECT COUNT(*) FROM case_files WHERE state='ruled'", [], |r| r.get(0))?;
        Ok((total, ruled))
    }
}
