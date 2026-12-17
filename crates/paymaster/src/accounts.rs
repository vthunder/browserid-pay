//! Accounts: an account's status (its balance, what needs the person, the
//! ceiling's use) and adding test credit to it.
//!
//! Accounts are made on first use and every account can be paid
//! (agreement-v2). The `can_pay` and `can_be_paid` columns are agreement-v1's
//! choices, still read for escrow agreements that have not settled.

use crate::db::{self, Db};
use crate::grant::{caller, refuse, Caller, Refusal, CHARGE_SCOPE, FUND_SCOPE, READ_SCOPE};
use crate::verify::Verify;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    pub can_pay: bool,
    pub can_be_paid: bool,
}

/// An account's two v1 choices; both off when there is no account yet.
pub fn flags(c: &Connection, account: &str) -> rusqlite::Result<Flags> {
    Ok(c.query_row("SELECT can_pay, can_be_paid FROM accounts WHERE identity=?1", params![account], |r| {
        Ok(Flags { can_pay: r.get(0)?, can_be_paid: r.get(1)? })
    })
    .optional()?
    .unwrap_or_default())
}

/// Set either v1 choice (`None` leaves it as it is), creating the account on
/// first touch.
pub fn set_flags(c: &Connection, account: &str, currency: &str, can_pay: Option<bool>, can_be_paid: Option<bool>) -> rusqlite::Result<Flags> {
    c.execute(
        "INSERT OR IGNORE INTO accounts(identity, currency, balance_minor, created_at) VALUES(?1, ?2, 0, ?3)",
        params![account, currency, db::now()],
    )?;
    if let Some(v) = can_pay {
        c.execute("UPDATE accounts SET can_pay=?2 WHERE identity=?1", params![account, v])?;
    }
    if let Some(v) = can_be_paid {
        c.execute("UPDATE accounts SET can_be_paid=?2 WHERE identity=?1", params![account, v])?;
    }
    flags(c, account)
}

/// The presentation's refusal: it did not verify (401) or it verified but
/// does not let the caller do this (403).
async fn verified(verify: &Verify, presentation: &str) -> Result<Caller, Refusal> {
    caller(verify, presentation).await.map_err(|e| refuse("verification_failed", e))
}

fn internal(e: impl std::fmt::Display) -> Refusal {
    refuse("internal", e.to_string())
}

/// `POST /api/accounts/status`: for `pay:read`, `pay:charge`, or the account
/// signed in as itself. The balance only with `pay:read` or as itself; the
/// ceiling only from a presented `pay:charge`.
pub async fn status(verify: &Verify, db: &Db, reader: &dyn chain::ChainReader, currency: &str, presentation: &str) -> Result<Value, Refusal> {
    let c = verified(verify, presentation).await?;
    let reads = c.has(READ_SCOPE) || c.is_itself();
    if !reads && !c.has(CHARGE_SCOPE) {
        return Err(refuse("no_grant", "needs pay:read or pay:charge from the account, or the account signed in as itself"));
    }
    let ceiling = c.charge_ceiling(currency).map_err(|e| refuse("no_grant", e))?;
    // The ceiling's windows run on the record's clock.
    let now = match &ceiling {
        Some(_) => reader.now().await.map_err(|e| refuse("record_unavailable", format!("record time: {e}")))?,
        None => 0,
    };
    let fm = crate::pay::fmt_minor;
    db.with(|conn| {
        let balance: i64 = conn.query_row("SELECT COALESCE((SELECT balance_minor FROM accounts WHERE identity=?1), 0)", params![c.account], |r| r.get(0))?;
        let funded = crate::deals::ever_funded(conn, &c.account)?;
        let mut needs = crate::deals::needs(conn, &c.account)?;
        if !funded {
            needs.insert(0, json!({ "kind": "add_funds", "detail": "No funding source yet: add test credit before an agent pays from this account." }));
        }
        let ceiling = match &ceiling {
            Some(cap) => {
                let (used, resets_at) = crate::deals::ceiling_window(conn, &c.account, &c.actor, cap.period, now)?;
                json!({ "amount": fm(cap.cap_minor), "currency": cap.currency, "window": cap.window, "used": fm(used), "resets_at": resets_at, "internal": cap.internal })
            }
            None => Value::Null,
        };
        Ok(json!({
            "balance": if reads { json!(fm(balance)) } else { Value::Null },
            "currency": currency,
            "can_pay": funded && !crate::deals::has_open_debt(conn, &c.account)?,
            "needs": needs,
            "ceiling": ceiling,
        }))
    })
    .map_err(internal)
}

/// What test credit allows.
pub struct TestCredit<'a> {
    pub on: bool,
    /// Most one request may add, in minor units.
    pub max_minor: i64,
    /// No balance past this, in minor units.
    pub ceiling_minor: i64,
    pub currency: &'a str,
    /// The last funding per account: one a minute.
    pub last: &'a Mutex<HashMap<String, Instant>>,
}

/// `POST /api/accounts/fund`: add test credit under `pay:fund`. Returns the
/// account and its balance; the caller then retries what it owes.
pub async fn fund(verify: &Verify, db: &Db, tc: &TestCredit<'_>, presentation: &str, amount: &str) -> Result<(String, i64), Refusal> {
    let c = verified(verify, presentation).await?;
    if !c.has(FUND_SCOPE) {
        return Err(refuse("no_grant", "needs pay:fund from the account"));
    }
    if !tc.on {
        return Err(refuse("test_credit_disabled", "this paymaster offers no test credit"));
    }
    let fm = crate::pay::fmt_minor;
    let minor = browserid_core::device::parse_money_minor(amount).map(|m| m as i64).ok_or_else(|| refuse("bad_request", "amount"))?;
    if minor <= 0 || minor > tc.max_minor {
        return Err(refuse("amount_out_of_range", format!("between 0.01 and {} per request", fm(tc.max_minor))));
    }
    {
        let mut last = tc.last.lock().expect("funding times");
        let now = Instant::now();
        last.retain(|_, t| now.duration_since(*t).as_secs() < 3600);
        if let Some(t) = last.get(&c.account) {
            let wait = 60u64.saturating_sub(now.duration_since(*t).as_secs());
            if wait > 0 {
                return Err(refuse("rate_limited", format!("try again in {wait}s")));
            }
        }
        last.insert(c.account.clone(), now);
    }
    let account = c.account.clone();
    let res = db.with(|conn| {
        let have: i64 = conn.query_row("SELECT COALESCE((SELECT balance_minor FROM accounts WHERE identity=?1), 0)", params![account], |r| r.get(0))?;
        if have + minor > tc.ceiling_minor {
            return Ok(Err(refuse("ceiling_reached", format!("test credit stops at {} per account; this account holds {}", fm(tc.ceiling_minor), fm(have)))));
        }
        let id = format!("dep_{}", crate::pay::random_id());
        let bal = Db::adjust(conn, &account, tc.currency, minor, "credit", Some(&id))?;
        Db::insert_receipt(
            conn,
            &db::Receipt { id, kind: "credit".into(), grantor: account.clone(), grantee: c.actor.clone(), warrant_key: None, amount_minor: minor, currency: tc.currency.into(), payee: None, memo: Some("test credit".into()), at: db::now() },
        )?;
        Ok(Ok(bal))
    });
    Ok((account.clone(), res.map_err(internal)??))
}
