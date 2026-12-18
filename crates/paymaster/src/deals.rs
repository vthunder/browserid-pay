//! agreement-v2: deals paid at completion.
//!
//! Nothing is taken when a deal is made. The person's manager asks the
//! paymaster to approve it (`approve`), which may place a hold. The deal then
//! runs on its own clock, read from the record (`clock`): rounds of delivery
//! and review. The buyer is charged when a delivery is acknowledged, when its
//! review window passes in silence, or when a ruling says so. A missed
//! delivery ends the deal and nothing is charged.
//!
//! A charge that fails is `failed`, retried by the timer and whenever the
//! debtor's account is funded, and after seven days `unpaid`: a debt. Paying
//! it later writes `paid` (late) and `settled`.
//!
//! Money is test credit. A hold is a reservation against the payer's balance
//! (`hold_active`); capturing it takes the money into the deal
//! (`captured_minor`), which a ruling then pays out or refunds.

use crate::agreements::{agreed_money, cites, confirmed, contract, contribution_minor, counts_as_evidence, internal, kind, money, record_unavailable, CommitRequest, Ctx};
use crate::db::{self, Db, Receipt};
use crate::grant::{caller, refuse, Period, Refusal, CHARGE_SCOPE};
use crate::pay::fmt_minor;
use crate::publish::value_band;
use chain::agreement as record;
use chain::ObjectView;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub const DAY: i64 = 86_400;
/// How long a failed charge stays `failed` before it is a debt.
pub const GRACE_SECS: i64 = 7 * DAY;
/// The payee, adjudicator, recipient and paymaster are paid into these.
const PAYMASTER_ACCOUNT: &str = "paymaster";

pub fn schema(c: &Connection) -> anyhow::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS deals (
           id TEXT PRIMARY KEY,
           state TEXT NOT NULL,
           payer TEXT NOT NULL,
           payee TEXT NOT NULL,
           payer_account TEXT NOT NULL,
           payee_account TEXT NOT NULL,
           manager TEXT NOT NULL,
           adjudicator TEXT NOT NULL,
           price_minor INTEGER NOT NULL,
           paymaster_fee_minor INTEGER NOT NULL,
           adjudicator_fee_minor INTEGER NOT NULL,
           -- The agreed contribution as JSON: its amount follows the price charged.
           contribution TEXT NOT NULL,
           currency TEXT NOT NULL,
           deliver_secs INTEGER NOT NULL,
           review_secs INTEGER NOT NULL,
           max_revisions INTEGER NOT NULL,
           held INTEGER NOT NULL,
           -- What a hold covers (price + fees + contribution), held or not:
           -- the ceiling counts it until the deal is charged or ends.
           hold_minor INTEGER NOT NULL,
           hold_active INTEGER NOT NULL DEFAULT 0,
           hold_expires_at INTEGER,
           captured_minor INTEGER NOT NULL DEFAULT 0,
           approved_at INTEGER NOT NULL,
           approved_time INTEGER NOT NULL,
           disputed_time INTEGER,
           refused TEXT,
           ruling TEXT,
           -- Once decided: acknowledged | silence | ruled.
           accepted TEXT,
           -- ruled: payee | payer | split.
           outcome TEXT,
           charged_price_minor INTEGER,
           failed_time INTEGER,
           unpaid_time INTEGER
         );
         CREATE INDEX IF NOT EXISTS deals_payer ON deals(payer_account, manager);
         CREATE INDEX IF NOT EXISTS deals_payee ON deals(payee_account);
         -- What a decided deal charges: at most one from each side.
         CREATE TABLE IF NOT EXISTS deal_charges (
           id TEXT PRIMARY KEY,
           deal TEXT NOT NULL,
           side TEXT NOT NULL,
           debtor TEXT NOT NULL,
           creditor TEXT NOT NULL,
           amount_minor INTEGER NOT NULL,
           -- JSON [[account, minor, ledger kind], ...]; sums to the amount.
           payouts TEXT NOT NULL,
           paid_time INTEGER
         );
         CREATE INDEX IF NOT EXISTS deal_charges_deal ON deal_charges(deal);
         CREATE INDEX IF NOT EXISTS deal_charges_debtor ON deal_charges(debtor, paid_time);
         -- The paymaster's own entries for a deal, as they should be on the
         -- record; a look writes again any the record is missing.
         CREATE TABLE IF NOT EXISTS deal_entries (
           deal TEXT NOT NULL,
           entry TEXT NOT NULL,
           payload TEXT NOT NULL,
           PRIMARY KEY (deal, entry)
         );
         -- Shared with agreement-v1: when each (account, manager) pair first
         -- committed or was approved, where its ceiling windows start.
         -- Approvals given on preconfirmed entries: until when the deal's
         -- proposal and acceptance may take to land before the deal is ended.
         CREATE TABLE IF NOT EXISTS provisional_approvals (
           deal TEXT PRIMARY KEY,
           until INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS ceilings (
           account TEXT NOT NULL,
           manager TEXT NOT NULL,
           first_commit_at INTEGER NOT NULL,
           PRIMARY KEY (account, manager)
         );",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Deal {
    pub id: String,
    /// `approved`, `delivered`, `changes`, `disputed`, `paid`, `failed`,
    /// `unpaid`, `settled`, `ended` or `refunded`.
    pub state: String,
    pub payer: String,
    pub payee: String,
    pub payer_account: String,
    pub payee_account: String,
    pub manager: String,
    pub adjudicator: String,
    pub price_minor: i64,
    pub paymaster_fee_minor: i64,
    pub adjudicator_fee_minor: i64,
    pub contribution: String,
    pub currency: String,
    pub deliver_secs: i64,
    pub review_secs: i64,
    pub max_revisions: i64,
    pub held: bool,
    pub hold_minor: i64,
    pub hold_active: bool,
    pub hold_expires_at: Option<i64>,
    pub captured_minor: i64,
    pub approved_time: i64,
    pub disputed_time: Option<i64>,
    pub refused: Option<String>,
    pub accepted: Option<String>,
    #[allow(dead_code)]
    pub outcome: Option<String>,
    pub charged_price_minor: Option<i64>,
    pub failed_time: Option<i64>,
    #[allow(dead_code)]
    pub unpaid_time: Option<i64>,
}

impl Deal {
    fn contribution_json(&self) -> Value {
        serde_json::from_str(&self.contribution).unwrap_or(Value::Null)
    }
    /// The party agent on `account`'s side, and its role.
    fn side_of(&self, account: &str) -> (&str, &'static str) {
        if account == self.payer_account { (&self.payer, "payer") } else { (&self.payee, "payee") }
    }
}

const COLS: &str = "id, state, payer, payee, payer_account, payee_account, manager, adjudicator, price_minor, paymaster_fee_minor, adjudicator_fee_minor, contribution, currency, deliver_secs, review_secs, max_revisions, held, hold_minor, hold_active, hold_expires_at, captured_minor, approved_time, disputed_time, refused, accepted, outcome, charged_price_minor, failed_time, unpaid_time";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Deal> {
    Ok(Deal {
        id: r.get(0)?,
        state: r.get(1)?,
        payer: r.get(2)?,
        payee: r.get(3)?,
        payer_account: r.get(4)?,
        payee_account: r.get(5)?,
        manager: r.get(6)?,
        adjudicator: r.get(7)?,
        price_minor: r.get(8)?,
        paymaster_fee_minor: r.get(9)?,
        adjudicator_fee_minor: r.get(10)?,
        contribution: r.get(11)?,
        currency: r.get(12)?,
        deliver_secs: r.get(13)?,
        review_secs: r.get(14)?,
        max_revisions: r.get(15)?,
        held: r.get(16)?,
        hold_minor: r.get(17)?,
        hold_active: r.get(18)?,
        hold_expires_at: r.get(19)?,
        captured_minor: r.get(20)?,
        approved_time: r.get(21)?,
        disputed_time: r.get(22)?,
        refused: r.get(23)?,
        accepted: r.get(24)?,
        outcome: r.get(25)?,
        charged_price_minor: r.get(26)?,
        failed_time: r.get(27)?,
        unpaid_time: r.get(28)?,
    })
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<Deal>> {
    c.query_row(&format!("SELECT {COLS} FROM deals WHERE id=?1"), params![id], row).optional()
}

#[derive(Debug, Clone)]
pub struct Charge {
    pub id: String,
    pub side: String,
    pub debtor: String,
    pub creditor: String,
    pub amount_minor: i64,
    pub payouts: Vec<(String, i64, String)>,
    pub paid_time: Option<i64>,
}

fn charges(c: &Connection, deal: &str) -> rusqlite::Result<Vec<Charge>> {
    let mut st = c.prepare("SELECT id, side, debtor, creditor, amount_minor, payouts, paid_time FROM deal_charges WHERE deal=?1 ORDER BY side='payee', id")?;
    let v = st
        .query_map(params![deal], |r| {
            let payouts: String = r.get(5)?;
            Ok(Charge {
                id: r.get(0)?,
                side: r.get(1)?,
                debtor: r.get(2)?,
                creditor: r.get(3)?,
                amount_minor: r.get(4)?,
                payouts: serde_json::from_str(&payouts).unwrap_or_default(),
                paid_time: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

/// What `GET /api/agreements/<id>` says of a v2 deal: its state, how it was
/// accepted, and `refused` while a ruling on the record is not carried out.
pub fn public_view(d: &Deal) -> Value {
    let mut v = json!({ "id": d.id, "state": d.state, "outcome": d.accepted });
    if let Some(r) = &d.refused {
        v["refused"] = json!(r);
    }
    v
}

/// Nothing more will happen to a deal in this state.
pub fn done_state(state: &str) -> bool {
    matches!(state, "paid" | "settled" | "ended" | "refunded")
}

pub fn look_view(d: &Deal) -> Value {
    let mut v = json!({ "state": d.state });
    if let Some(r) = &d.refused {
        v["refused"] = json!(r);
    }
    v
}

/// What an approval answers, the first time and on every repeat.
pub fn approved_view(d: &Deal) -> Value {
    let mut v = json!({ "state": "approved", "held": d.held });
    if let Some(t) = d.hold_expires_at.filter(|_| d.held) {
        v["hold_expires_at"] = json!(t);
    }
    v
}

// ---------------------------------------------------------------------------
// Balances, holds, limits.

/// The balance less every active hold on it.
pub fn available(c: &Connection, account: &str) -> rusqlite::Result<i64> {
    let bal: i64 = c.query_row("SELECT COALESCE((SELECT balance_minor FROM accounts WHERE identity=?1), 0)", params![account], |r| r.get(0))?;
    let held: i64 = c.query_row("SELECT COALESCE(SUM(hold_minor), 0) FROM deals WHERE payer_account=?1 AND hold_active=1", params![account], |r| r.get(0))?;
    Ok(bal - held)
}

/// On test credit an account has a funding source once it has ever been
/// funded.
pub fn ever_funded(c: &Connection, account: &str) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM ledger WHERE identity=?1 AND kind='credit')", params![account], |r| r.get(0))
}

/// An `unpaid` against this account that it has not paid.
pub fn has_open_debt(c: &Connection, account: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM deal_charges ch JOIN deals d ON d.id=ch.deal
           WHERE ch.debtor=?1 AND ch.paid_time IS NULL AND d.unpaid_time IS NOT NULL)",
        params![account],
        |r| r.get(0),
    )
}

/// The largest price approved for a person: `base` plus `base` for each deal
/// they have paid or been paid for, at most 100 × base.
pub fn deal_limit(c: &Connection, person: &str, base: i64) -> rusqlite::Result<i64> {
    let done: i64 = c.query_row(
        "SELECT COUNT(*) FROM deals d JOIN deal_charges ch ON ch.deal=d.id AND ch.side='payer'
           WHERE ch.paid_time IS NOT NULL AND d.charged_price_minor > 0 AND (d.payer_account=?1 OR d.payee_account=?1)",
        params![person],
        |r| r.get(0),
    )?;
    Ok(base.saturating_mul(done + 1).min(base.saturating_mul(100)))
}

/// Check 9's count for an (account, manager) pair, and when the window
/// starts again: every deal approved and not yet charged or ended, at its
/// hold amount, plus the payer's charges paid in the current window (and
/// those owed). Windows tile from the pair's first commit or approval.
pub fn ceiling_window(c: &Connection, account: &str, manager: &str, period: Period, now: i64) -> rusqlite::Result<(i64, Option<i64>)> {
    let first: Option<i64> = c
        .query_row("SELECT first_commit_at FROM ceilings WHERE account=?1 AND manager=?2", params![account, manager], |r| r.get(0))
        .optional()?;
    let Some(first) = first else { return Ok((0, None)) };
    let (from, next) = period.around(first, now);
    let open: i64 = c.query_row(
        "SELECT COALESCE(SUM(hold_minor), 0) FROM deals WHERE payer_account=?1 AND manager=?2 AND accepted IS NULL AND state <> 'ended'",
        params![account, manager],
        |r| r.get(0),
    )?;
    let charged: i64 = c.query_row(
        "SELECT COALESCE(SUM(ch.amount_minor), 0) FROM deal_charges ch JOIN deals d ON d.id=ch.deal
           WHERE ch.side='payer' AND d.payer_account=?1 AND d.manager=?2 AND (ch.paid_time IS NULL OR ch.paid_time >= ?3)",
        params![account, manager, from],
        |r| r.get(0),
    )?;
    // v1 commits in the same window still count.
    let committed = crate::agreements::ceiling_used(c, account, manager, period, now)?;
    Ok((open + charged + committed, next))
}

fn card_fee(cx: &Ctx<'_>, amount: i64) -> i64 {
    if amount <= 0 {
        return 0;
    }
    cx.card_fee_fixed_minor + (amount * cx.card_fee_bps + 9_999) / 10_000
}

// ---------------------------------------------------------------------------
// Approval.

fn schedule(m: &Value) -> Result<(i64, i64, i64), Refusal> {
    let s = m.get("schedule").ok_or_else(|| refuse("bad_schedule", "the terms carry no schedule"))?;
    let secs = |k: &str| s.get(k).and_then(|v| v.as_i64()).filter(|n| *n > 0).ok_or_else(|| refuse("bad_schedule", format!("schedule.{k} must be whole seconds above zero")));
    let (deliver, review) = (secs("deliver_secs")?, secs("review_secs")?);
    let revisions = s.get("max_revisions").and_then(|v| v.as_i64()).filter(|n| (0..=10).contains(n)).ok_or_else(|| refuse("bad_schedule", "schedule.max_revisions must be 0 to 10"))?;
    Ok((deliver, review, revisions))
}

/// `POST /api/approve`: say yes to a deal before work starts, and place a
/// hold when the terms ask for one. Checks 1–10 of agreement-v2, in order.
pub async fn approve(cx: &Ctx<'_>, req: CommitRequest) -> Result<Deal, Refusal> {
    let id = req.agreement.as_str();
    if !record::valid_id(id) {
        return Err(refuse("bad_request", "agreement"));
    }

    // 1. The grant: pay:charge with a cap. Account = grantor; manager = grantee.
    let who = caller(cx.verify, &req.presentation).await.map_err(|e| refuse("no_grant", e))?;
    // A grant that names no amount is held to this paymaster's internal cap.
    let ceiling = who.charge_ceiling(cx.currency).map_err(|e| refuse("no_grant", e))?.ok_or_else(|| refuse("no_grant", "the grant carries no pay:charge"))?;
    let (account, manager) = (who.account, who.actor);

    // A repeat returns the first result and places no second hold.
    if let Some(d) = cx.db.with(|c| Ok(get(c, id)?)).map_err(internal)? {
        if d.payer_account != account {
            return Err(refuse("not_your_agent", "this deal was approved for another account"));
        }
        republish(cx, &d).await;
        return Ok(d);
    }
    if cx.db.with(|c| crate::agreements::get(c, id)).map_err(internal)?.is_some() {
        return Err(refuse("escrow_retired", "this agreement is an escrow agreement"));
    }

    // 2. A contract, for agreement-v2: preconfirmed entries are enough to
    // approve on (see `contract_with`); the deal timer ends it if they never land.
    let k = crate::agreements::contract_with(cx, id, true).await?;
    let provisional = k.provisional;
    let p = &k.proposal.value;
    if p.get("v").and_then(|v| v.as_i64()) != Some(2) {
        return Err(refuse("escrow_retired", "escrow (v 1) agreements are no longer committed; propose a v 2 agreement"));
    }
    // 3. This paymaster. 4. The paying agent acts for this account.
    k.names(cx.identity)?;
    if k.payer_person() != account {
        return Err(refuse("not_your_agent", format!("{} does not act for {account}", k.payer)));
    }

    // 5. The money part both parties signed, its fee, currency and schedule.
    let m = agreed_money(p, &req.terms)?;
    if m.get("v").and_then(|v| v.as_i64()) != Some(2) {
        return Err(refuse("terms_mismatch", "the money part is not v 2"));
    }
    let null = Value::Null;
    let price_v = m.get("price").unwrap_or(&null);
    let price = money(price_v, "price")?;
    if price <= 0 {
        return Err(refuse("bad_request", "price must be positive"));
    }
    let fees = m.get("fees").unwrap_or(&null);
    let paymaster_fee = fees.get("paymaster").map(|v| money(v, "fees.paymaster")).transpose()?.unwrap_or(0);
    let adjudicator_fee = fees.get("adjudicator").map(|v| money(v, "fees.adjudicator")).transpose()?.unwrap_or(0);
    let contribution = m.get("contribution").cloned().unwrap_or(Value::Null);
    let contribution_at_price = contribution_minor(&contribution, price)?;
    if paymaster_fee < cx.fee_minor {
        return Err(refuse("fee_too_low", format!("this paymaster's fee is {}", fmt_minor(cx.fee_minor))));
    }
    if let Some(cur) = price_v.get("currency").and_then(|v| v.as_str()) {
        if cur != cx.currency {
            return Err(refuse("unsupported_currency", format!("the price is in {cur}")));
        }
    }
    if ceiling.currency != cx.currency {
        return Err(refuse("unsupported_currency", format!("the ceiling is in {}", ceiling.currency)));
    }
    let held = match m.get("payment").and_then(|v| v.as_str()).unwrap_or("on_completion") {
        "on_completion" => false,
        "held" => true,
        other => return Err(refuse("bad_request", format!("payment {other} is neither on_completion nor held"))),
    };
    let (deliver_secs, review_secs, max_revisions) = schedule(&m)?;
    let hold_minor = price + paymaster_fee + contribution_at_price + adjudicator_fee;

    // The record's time now stands for the approval's (A) until the
    // `approved` entry has its own; a paymaster that cannot read it
    // approves nothing.
    let a = cx.reader.now().await.map_err(|e| record_unavailable(format!("record time: {e}")))?;

    // 6. A hold only where holds are offered, and only for a deal that fits.
    let hold_expires_at = if held {
        if cx.hold_secs <= 0 {
            return Err(refuse("holds_not_offered", "this paymaster places no holds"));
        }
        let longest = (deliver_secs + review_secs) * (1 + max_revisions);
        if longest + DAY > cx.hold_secs {
            return Err(refuse("does_not_fit_hold", format!("the deal may run {longest}s; a hold lasts {}s, a day of which is kept for a dispute", cx.hold_secs)));
        }
        Some(a + cx.hold_secs)
    } else {
        None
    };
    let payee_account = k.payee_person().to_string();
    let (payer, payee, adjudicator) = (k.payer.clone(), k.payee.clone(), k.adjudicator.clone());

    let done = cx
        .db
        .with(|c| {
            let tx = c.transaction()?;
            if let Some(d) = get(&tx, id)? {
                return Ok(if d.payer_account == account { Ok((d, false)) } else { Err(refuse("not_your_agent", "this deal was approved for another account")) });
            }
            // 7. Deal limits: the lower of the two sides decides.
            let limit = deal_limit(&tx, &account, cx.deal_limit_base_minor)?.min(deal_limit(&tx, &payee_account, cx.deal_limit_base_minor)?);
            if price > limit {
                return Ok(Err(refuse("over_deal_limit", format!("{} is over the {} this paymaster approves for these two yet", fmt_minor(price), fmt_minor(limit)))));
            }
            // 8. No open debt on the paying side.
            if has_open_debt(&tx, &account)? {
                return Ok(Err(refuse("open_debt", format!("{account} has a debt here to pay first"))));
            }
            // 9. The ceiling, as a backstop.
            let (used, _) = ceiling_window(&tx, &account, &manager, ceiling.period, a)?;
            if used + hold_minor > ceiling.cap_minor {
                return Ok(Err(refuse("over_ceiling", format!(
                    "{} is more than the {} left of the {} ceiling ({} in use)",
                    fmt_minor(hold_minor), fmt_minor((ceiling.cap_minor - used).max(0)), fmt_minor(ceiling.cap_minor), fmt_minor(used)
                ))));
            }
            // 10. The payer can pay.
            if held {
                if available(&tx, &account)? < hold_minor {
                    return Ok(Err(refuse("payment_failed", "the hold does not fit what the account has free")));
                }
            } else if !ever_funded(&tx, &account)? {
                return Ok(Err(refuse("payment_failed", format!("{account} has no funding source yet"))));
            }
            tx.execute("INSERT OR IGNORE INTO ceilings(account, manager, first_commit_at) VALUES(?1, ?2, ?3)", params![account, manager, a])?;
            tx.execute(
                "INSERT INTO deals(id, state, payer, payee, payer_account, payee_account, manager, adjudicator, price_minor, paymaster_fee_minor, adjudicator_fee_minor, contribution, currency, deliver_secs, review_secs, max_revisions, held, hold_minor, hold_active, hold_expires_at, approved_at, approved_time)
                 VALUES(?1,'approved',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?16,?18,?19,?20)",
                params![id, payer, payee, account, payee_account, manager, adjudicator, price, paymaster_fee, adjudicator_fee, contribution.to_string(), cx.currency, deliver_secs, review_secs, max_revisions, held, hold_minor, hold_expires_at, db::now(), a],
            )?;
            let mut payload = json!({ "v": 2, "id": id, "held": held });
            if let Some(t) = hold_expires_at {
                payload["hold_expires_at"] = json!(t);
            }
            tx.execute("INSERT INTO deal_entries(deal, entry, payload) VALUES(?1, 'approved', ?2)", params![id, payload.to_string()])?;
            if provisional {
                tx.execute("INSERT OR REPLACE INTO provisional_approvals(deal, until) VALUES(?1, ?2)", params![id, a + crate::agreements::LAND_WITHIN_SECS])?;
            }
            let d = get(&tx, id)?.expect("just inserted");
            tx.commit()?;
            Ok(Ok((d, true)))
        })
        .map_err(internal)??;
    let (d, new) = done;
    if new {
        publish_entry(cx, &d.id, "approved").await;
    }
    Ok(d)
}

async fn publish_entry(cx: &Ctx<'_>, id: &str, entry: &str) {
    let payload = cx.db.with(|c| Ok(c.query_row("SELECT payload FROM deal_entries WHERE deal=?1 AND entry=?2", params![id, entry], |r| r.get::<_, String>(0)).optional()?));
    if let Ok(Some(p)) = payload {
        cx.publisher.entry(id, entry, serde_json::from_str(&p).unwrap_or(Value::Null)).await;
    }
}

/// Write again whichever of this deal's entries the record does not have.
async fn republish(cx: &Ctx<'_>, d: &Deal) {
    if cx.identity.is_empty() {
        return;
    }
    let entries: Vec<String> = cx
        .db
        .with(|c| {
            let mut st = c.prepare("SELECT entry FROM deal_entries WHERE deal=?1")?;
            let v = st.query_map(params![d.id], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            Ok(v)
        })
        .unwrap_or_default();
    for e in entries {
        if matches!(record::read_entry(cx.reader, &d.id, cx.identity, &e).await, Ok(None)) {
            publish_entry(cx, &d.id, &e).await;
        }
    }
}

// ---------------------------------------------------------------------------
// The deal's clock.

#[derive(Debug, PartialEq)]
pub enum Clock {
    /// Still running: `approved` (waiting for a delivery), `delivered` (in
    /// review) or `changes` (waiting for a delivery after changes).
    Open(&'static str),
    /// `acknowledged` or `silence`.
    Accepted(&'static str),
    /// A round passed without its delivery: the deal ends.
    Missed,
    /// A party disputed, at this record time.
    Disputed(i64),
}

/// The deal's clock (agreement-v2, "The deal's clock"), from approval time
/// `a`, the parties' confirmed evidence in record order, and the record's
/// time now. An entry counts when it comes after the approval in record
/// order (`a_block`; by time only while the approval has no place yet):
/// a delivery in the approval's own block, at the same second, counts.
pub fn clock(d: &Deal, a: i64, a_block: Option<u64>, evidence: &[ObjectView], now: i64) -> Clock {
    enum S {
        /// Waiting for the delivery of a round that started at this time.
        Awaiting(i64),
        /// In review of a delivery made at this time.
        Reviewing(i64),
    }
    let lapsed = |s: &S, t: i64| match *s {
        S::Awaiting(start) => t > start + d.deliver_secs,
        S::Reviewing(at) => t > at + d.review_secs,
    };
    let (mut s, mut counted) = (S::Awaiting(a), 0);
    for o in evidence {
        let Some(t) = o.time else { continue };
        let before = match (a_block, o.block) {
            (Some(ab), Some(b)) => b <= ab,
            _ => t <= a,
        };
        if before {
            continue;
        }
        if lapsed(&s, t) {
            break;
        }
        let by_payer = o.creator == d.payer;
        match (kind(o), &s) {
            ("dispute", _) => return Clock::Disputed(t),
            ("delivery", S::Awaiting(_)) if o.creator == d.payee => s = S::Reviewing(t),
            ("acknowledgement", S::Reviewing(_)) if by_payer && o.value.get("ok") != Some(&json!(false)) => return Clock::Accepted("acknowledged"),
            ("changes", S::Reviewing(_)) if by_payer && counted < d.max_revisions => {
                counted += 1;
                s = S::Awaiting(t);
            }
            _ => {}
        }
    }
    match s {
        S::Awaiting(_) if lapsed(&s, now) => Clock::Missed,
        S::Reviewing(_) if lapsed(&s, now) => Clock::Accepted("silence"),
        S::Awaiting(_) if counted > 0 => Clock::Open("changes"),
        S::Awaiting(_) => Clock::Open("approved"),
        S::Reviewing(_) => Clock::Open("delivered"),
    }
}

/// The time the deal's clock starts and the approval's place in record
/// order: the `approved` entry's once it is confirmed, else the record's time
/// at the approval and no place.
async fn approval_time(cx: &Ctx<'_>, d: &Deal) -> (i64, Option<u64>) {
    match record::read_entry(cx.reader, &d.id, cx.identity, "approved").await {
        Ok(Some(o)) if confirmed(&o) && cites(&o, &d.id) => (o.time.unwrap_or(d.approved_time), o.block),
        _ => (d.approved_time, None),
    }
}

/// `POST /api/agreements/<id>/look` for a v2 deal: apply the clock, a
/// ruling, or a replacement adjudicator, then collect what is owed.
pub async fn look(cx: &Ctx<'_>, id: &str) -> Result<Deal, Refusal> {
    let known = || cx.db.with(|c| Ok(get(c, id)?)).map_err(internal)?.ok_or_else(|| refuse("not_found", id.to_string()));
    let d = known()?;
    republish(cx, &d).await;
    let now = cx.reader.now().await.map_err(|e| record_unavailable(format!("record time: {e}")))?;
    if !settle_provisional(cx, &d, now).await? {
        return known();
    }
    if d.accepted.is_none() && d.state != "ended" {
        decide(cx, &d, now).await?;
    }
    let credited = collect(cx, id, now).await?;
    retry_accounts(cx, credited, now).await;
    known()
}

/// An approval given on preconfirmed entries: once the proposal and the
/// acceptance are confirmed it is an ordinary approval (true: go on); if
/// they have not landed by the deadline the deal ends, nothing charged and
/// any hold let go (false); until then nothing else moves (false).
async fn settle_provisional(cx: &Ctx<'_>, d: &Deal, now: i64) -> Result<bool, Refusal> {
    let until: Option<i64> = cx
        .db
        .with(|c| Ok(c.query_row("SELECT until FROM provisional_approvals WHERE deal=?1", params![d.id], |r| r.get(0)).optional()?))
        .map_err(internal)?;
    let Some(until) = until else { return Ok(true) };
    match contract(cx, &d.id).await {
        Ok(_) => {
            cx.db.with(|c| Ok(c.execute("DELETE FROM provisional_approvals WHERE deal=?1", params![d.id])?)).map_err(internal)?;
            Ok(true)
        }
        Err(e) if e.error == "no_contract" && now > until => {
            tracing::warn!(id = d.id, "approved on preconfirmed entries that never landed: the deal ends");
            cx.db
                .with(|c| {
                    let tx = c.transaction()?;
                    tx.execute("UPDATE deals SET state='ended', hold_active=0 WHERE id=?1 AND accepted IS NULL", params![d.id])?;
                    tx.execute("DELETE FROM provisional_approvals WHERE deal=?1", params![d.id])?;
                    tx.commit()?;
                    Ok(())
                })
                .map_err(internal)?;
            Ok(false)
        }
        Err(e) if e.error == "no_contract" => Ok(false),
        Err(e) => Err(e),
    }
}

async fn decide(cx: &Ctx<'_>, d: &Deal, now: i64) -> Result<(), Refusal> {
    let id = d.id.as_str();
    let evidence: Vec<ObjectView> = record::read_evidence(cx.reader, id, &[&d.payer, &d.payee]).await.map_err(record_unavailable)?
        .into_iter()
        .filter(|o| counts_as_evidence(o, id))
        .collect();
    let (a, a_block) = approval_time(cx, d).await;
    let set_state = |state: &str, disputed_time: Option<i64>| {
        cx.db
            .with(|c| Ok(c.execute("UPDATE deals SET state=?2, disputed_time=COALESCE(disputed_time, ?3) WHERE id=?1 AND accepted IS NULL AND state<>'ended'", params![id, state, disputed_time])?))
            .map_err(internal)
    };
    // A hold that has run out reserves nothing more.
    if d.hold_active && d.hold_expires_at.is_some_and(|x| now >= x) {
        cx.db.with(|c| Ok(c.execute("UPDATE deals SET hold_active=0 WHERE id=?1", params![id])?)).map_err(internal)?;
    }

    if d.state != "disputed" {
        match clock(d, a, a_block, &evidence, now) {
            Clock::Open(state) => {
                set_state(state, None)?;
                return Ok(());
            }
            Clock::Accepted(how) => return charge(cx, id, how, None).await,
            Clock::Missed => {
                // Ended undelivered: nothing charged, no entry, the hold let go.
                cx.db.with(|c| Ok(c.execute("UPDATE deals SET state='ended', hold_active=0 WHERE id=?1 AND accepted IS NULL", params![id])?)).map_err(internal)?;
                return Ok(());
            }
            Clock::Disputed(t) => {
                set_state("disputed", Some(t))?;
            }
        }
    }

    // Disputed: the adjudicator the deal currently names decides, by a ruling
    // later in the record's order than the dispute.
    let d = cx.db.with(|c| Ok(get(c, id)?)).map_err(internal)?.ok_or_else(|| refuse("not_found", id.to_string()))?;
    let dispute = evidence.iter().find(|o| {
        kind(o) == "dispute"
            && match (a_block, o.block) {
                (Some(ab), Some(b)) => b > ab,
                _ => o.time.is_some_and(|t| t > a),
            }
    });
    let ruling = record::read_entry(cx.reader, id, &d.adjudicator, "ruling").await.map_err(record_unavailable)?
        .filter(|r| confirmed(r) && cites(r, id))
        .filter(|r| dispute.is_some_and(|x| r.block > x.block));
    if let Some(r) = ruling {
        match read_ruling(&d, &r.value, cx.seal) {
            Ok(ruled) => return charge(cx, id, "ruled", Some(ruled)).await,
            Err(x) => {
                tracing::warn!(id, error = x.error, detail = ?x.detail, "ruling on the record not carried out");
                cx.db.with(|c| Ok(c.execute("UPDATE deals SET refused=?2 WHERE id=?1 AND accepted IS NULL", params![id, x.error])?)).map_err(internal)?;
            }
        }
    }
    replace_adjudicator(cx, &d, &evidence, now).await?;
    // Still open a day before the hold runs out: capture it, and pay nobody
    // until the ruling.
    if d.hold_active && d.hold_expires_at.is_some_and(|x| now >= x - DAY && now < x) {
        let captured = cx.db.with(|c| {
            let tx = c.transaction()?;
            let Some(d) = get(&tx, id)? else { return Ok(false) };
            if !d.hold_active || d.accepted.is_some() {
                return Ok(false);
            }
            if Db::adjust(&tx, &d.payer_account, &d.currency, -d.hold_minor, "hold_capture", Some(&format!("deal:{id}"))).is_err() {
                return Ok(false);
            }
            tx.execute("UPDATE deals SET hold_active=0, captured_minor=?2 WHERE id=?1", params![id, d.hold_minor])?;
            tx.commit()?;
            Ok(true)
        });
        match captured {
            Ok(true) => tracing::info!(id, "hold captured: the dispute is still open a day before it runs out"),
            Ok(false) => tracing::warn!(id, "hold not captured"),
            Err(e) => return Err(internal(e)),
        }
    }
    Ok(())
}

/// A ruling's decision: the outcome, the part of the price charged, and who
/// bears the adjudicator's fee.
pub struct Ruled {
    pub outcome: String,
    pub price_minor: i64,
    pub fee_bearer: &'static str,
    pub ruling: String,
}

/// Read a ruling as v1 does (a sealed `v: 2` copy opened and checked, or a
/// `v: 1` ruling in the clear). Every refusal is `ruling_…`.
fn read_ruling(d: &Deal, entry: &Value, seal: &chain::seal::SealKey) -> Result<Ruled, Refusal> {
    let sealed = chain::ruling::is_sealed(entry);
    let opened;
    let ruling = if sealed {
        opened = chain::ruling::open(entry, &d.id, chain::ruling::Copy::Paymaster, seal).map_err(|r| refuse(r.code, r.detail))?;
        &opened
    } else {
        entry
    };
    let invalid = if sealed { "ruling_does_not_add_up" } else { "ruling_invalid" };
    let outcome = ruling.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    let price_minor = match outcome {
        "payee" => d.price_minor,
        "payer" => 0,
        "split" => {
            let amount = |k: &str| ruling.pointer(&format!("/split/{k}")).and_then(|v| money(v, k).ok()).ok_or_else(|| refuse(invalid, format!("split.{k} is not an amount")));
            let (a, b) = (amount("payee")?, amount("payer")?);
            if a + b != d.price_minor {
                return Err(refuse(invalid, "the split does not add up to the price"));
            }
            a
        }
        _ => return Err(refuse("ruling_invalid", "outcome")),
    };
    // "escrow" (v1's default) reads as "payer".
    let fee_bearer = if ruling.get("fee").and_then(|v| v.as_str()) == Some("payee") { "payee" } else { "payer" };
    Ok(Ruled { outcome: outcome.into(), price_minor, fee_bearer, ruling: ruling.to_string() })
}

/// Both parties naming the same other adjudicator, after the ruling window,
/// with no ruling carried out: the paymaster takes it up (agreement-v1,
/// Flow 6). Every account can be paid, so nothing else is asked of it.
async fn replace_adjudicator(cx: &Ctx<'_>, d: &Deal, evidence: &[ObjectView], now: i64) -> Result<(), Refusal> {
    let nomination = |who: &str| -> Option<String> {
        evidence
            .iter()
            .filter(|o| o.creator == who && kind(o) == "replace_adjudicator")
            .filter_map(|o| o.value.get("adjudicator").and_then(|v| v.as_str()).map(String::from))
            .next_back()
    };
    let (Some(a), Some(b)) = (nomination(&d.payer), nomination(&d.payee)) else { return Ok(()) };
    if a != b || a == d.adjudicator || a.is_empty() || a.contains('/') {
        return Ok(());
    }
    if d.disputed_time.is_none_or(|t| now <= t + cx.ruling_window_secs) {
        return Ok(());
    }
    let changed = cx
        .db
        .with(|c| Ok(c.execute("UPDATE deals SET adjudicator=?2, refused=NULL WHERE id=?1 AND state='disputed' AND accepted IS NULL AND adjudicator=?3", params![d.id, a, d.adjudicator])?))
        .map_err(internal)?;
    if changed == 1 {
        cx.publisher.adjudicator_replaced(&d.id, &d.adjudicator, &a).await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Charging.

/// Decide what a deal charges, once: the payer's charge and anything the
/// payee owes. A captured hold pays the payer's part and the rest of it is
/// refunded now.
async fn charge(cx: &Ctx<'_>, id: &str, accepted: &str, ruled: Option<Ruled>) -> Result<(), Refusal> {
    let res = cx.db.with(|c| {
        let tx = c.transaction()?;
        let Some(d) = get(&tx, id)? else { return Ok(Ok(false)) };
        if d.accepted.is_some() || d.state == "ended" {
            return Ok(Ok(false));
        }
        let price = ruled.as_ref().map_or(d.price_minor, |r| r.price_minor);
        let bearer = ruled.as_ref().map(|r| r.fee_bearer);
        let contribution = if price > 0 {
            match contribution_minor(&d.contribution_json(), price) {
                Ok(v) => v,
                Err(x) => return Ok(Err(x)),
            }
        } else {
            0
        };
        let paymaster_fee = if price > 0 { d.paymaster_fee_minor } else { 0 };
        let card = card_fee(cx, price).min(price);
        let fee_by = |side: &str| if bearer == Some(side) { d.adjudicator_fee_minor } else { 0 };
        let recipient = d.contribution_json().get("recipient").and_then(|v| v.as_str()).filter(|r| !r.is_empty()).map(String::from);

        let payer_total = price + paymaster_fee + contribution + fee_by("payer");
        let mut payer_payouts = vec![
            (d.payee_account.clone(), price - card, "payout".to_string()),
            (PAYMASTER_ACCOUNT.to_string(), paymaster_fee + card, "paymaster_fee".to_string()),
            (d.adjudicator.clone(), fee_by("payer"), "adjudicator_fee".to_string()),
        ];
        match &recipient {
            Some(r) => payer_payouts.push((r.clone(), contribution, "contribution".into())),
            None => payer_payouts[1].1 += contribution,
        }
        // A captured payment refunded to the payer still owes its card fee.
        let refund = d.captured_minor - payer_total.min(d.captured_minor);
        let refund_card_fee = if d.captured_minor > 0 && price == 0 { card_fee(cx, d.captured_minor) } else { 0 };
        let payee_payouts = vec![
            (d.adjudicator.clone(), fee_by("payee"), "adjudicator_fee".to_string()),
            (PAYMASTER_ACCOUNT.to_string(), refund_card_fee, "card_fee".to_string()),
        ];
        let payee_total = fee_by("payee") + refund_card_fee;

        let reference = format!("deal:{id}");
        let mut refunded = false;
        if refund > 0 {
            Db::adjust(&tx, &d.payer_account, &d.currency, refund, "refund", Some(&reference))?;
            tx.execute("UPDATE deals SET captured_minor=captured_minor-?2 WHERE id=?1", params![id, refund])?;
            let payload = json!({ "v": 2, "id": id });
            if price == 0 {
                tx.execute("INSERT OR IGNORE INTO deal_entries(deal, entry, payload) VALUES(?1, 'refunded', ?2)", params![id, payload.to_string()])?;
                refunded = true;
            }
        }
        let insert = |side: &str, debtor: &str, creditor: &str, amount: i64, payouts: Vec<(String, i64, String)>| -> rusqlite::Result<()> {
            if amount <= 0 {
                return Ok(());
            }
            let payouts: Vec<_> = payouts.into_iter().filter(|p| p.1 > 0).collect();
            tx.execute(
                "INSERT OR IGNORE INTO deal_charges(id, deal, side, debtor, creditor, amount_minor, payouts) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![format!("{id}:{side}"), id, side, debtor, creditor, amount, serde_json::to_string(&payouts).expect("json")],
            )?;
            Ok(())
        };
        let payee_creditor = if fee_by("payee") > 0 { d.adjudicator.clone() } else { PAYMASTER_ACCOUNT.to_string() };
        insert("payer", &d.payer_account, &d.payee_account, payer_total, payer_payouts)?;
        insert("payee", &d.payee_account, &payee_creditor, payee_total, payee_payouts)?;
        if payer_total == 0 {
            tx.execute("UPDATE deals SET hold_active=0 WHERE id=?1", params![id])?;
        }
        let (outcome, ruling) = match &ruled {
            Some(r) => (Some(r.outcome.clone()), Some(r.ruling.clone())),
            None => (None, None),
        };
        tx.execute(
            "UPDATE deals SET accepted=?2, outcome=?3, ruling=?4, charged_price_minor=?5, refused=NULL WHERE id=?1",
            params![id, accepted, outcome, ruling, price],
        )?;
        tx.commit()?;
        Ok(Ok(refunded))
    });
    if res.map_err(internal)?? {
        publish_entry(cx, id, "refunded").await;
    }
    Ok(())
}

/// Take one charge if the debtor can pay it. Returns the accounts it paid.
fn try_charge(tx: &Connection, deal: &str, ch: &Charge, now: i64) -> anyhow::Result<Option<Vec<String>>> {
    let d = get(tx, deal)?.ok_or_else(|| anyhow::anyhow!("no deal {deal}"))?;
    let reference = format!("deal:{deal}");
    if ch.side == "payer" && d.captured_minor > 0 {
        // Paid from what was captured.
        anyhow::ensure!(d.captured_minor >= ch.amount_minor, "the capture does not cover the charge");
        tx.execute("UPDATE deals SET captured_minor=captured_minor-?2 WHERE id=?1", params![deal, ch.amount_minor])?;
    } else {
        let mut free = available(tx, &ch.debtor)?;
        if ch.side == "payer" && d.hold_active {
            free += d.hold_minor;
        }
        if free < ch.amount_minor {
            return Ok(None);
        }
        if ch.side == "payer" {
            tx.execute("UPDATE deals SET hold_active=0 WHERE id=?1", params![deal])?;
        }
        Db::adjust(tx, &ch.debtor, &d.currency, -ch.amount_minor, "charge", Some(&reference))?;
    }
    let paid: i64 = ch.payouts.iter().map(|p| p.1).sum();
    anyhow::ensure!(paid == ch.amount_minor, "charge does not balance: {paid} vs {}", ch.amount_minor);
    for (to, amount, kind) in &ch.payouts {
        Db::adjust(tx, to, &d.currency, *amount, kind, Some(&reference))?;
    }
    tx.execute("UPDATE deal_charges SET paid_time=?2 WHERE id=?1", params![ch.id, now])?;
    Db::insert_receipt(
        tx,
        &Receipt { id: format!("{}:{now}", ch.id), kind: format!("deal:{}", ch.side), grantor: ch.debtor.clone(), grantee: d.manager.clone(), warrant_key: None, amount_minor: ch.amount_minor, currency: d.currency.clone(), payee: Some(ch.creditor.clone()), memo: Some(deal.to_string()), at: db::now() },
    )?;
    Ok(Some(ch.payouts.iter().map(|p| p.0.clone()).collect()))
}

/// Try every charge a decided deal still owes, then bring its state and
/// entries up to date. Returns the accounts it paid, whose own debts are
/// tried next (earnings pay a debt first).
async fn collect(cx: &Ctx<'_>, id: &str, now: i64) -> Result<Vec<String>, Refusal> {
    type Attest = (String, &'static str, Value);
    let res = cx.db.with(|c| {
        let tx = c.transaction()?;
        let Some(d) = get(&tx, id)? else { return Ok(None) };
        if d.accepted.is_none() {
            return Ok(None);
        }
        let mut credited = Vec::new();
        for ch in charges(&tx, id)?.iter().filter(|ch| ch.paid_time.is_none()) {
            if let Some(paid) = try_charge(&tx, id, ch, now)? {
                credited.extend(paid);
            }
        }
        let d = get(&tx, id)?.expect("exists");
        let all = charges(&tx, id)?;
        let mut new_entries: Vec<String> = vec![];
        let mut attest: Vec<Attest> = vec![];
        let mut add = |entry: &str, payload: Value| -> rusqlite::Result<bool> {
            let n = tx.execute("INSERT OR IGNORE INTO deal_entries(deal, entry, payload) VALUES(?1, ?2, ?3)", params![id, entry, payload.to_string()])?;
            if n == 1 {
                new_entries.push(entry.to_string());
            }
            Ok(n == 1)
        };
        let entry = |name: &str| -> rusqlite::Result<Option<Value>> {
            Ok(tx.query_row("SELECT payload FROM deal_entries WHERE deal=?1 AND entry=?2", params![id, name], |r| r.get::<_, String>(0)).optional()?.and_then(|p| serde_json::from_str(&p).ok()))
        };
        let refunded = entry("refunded")?.is_some();
        let unpaid = entry("unpaid")?;
        let accepted = d.accepted.clone().unwrap_or_default();
        let owed: Vec<&Charge> = all.iter().filter(|ch| ch.paid_time.is_none()).collect();
        let debt = |debtor: &str, band: &Value, open: bool| -> Attest {
            let (agent, role) = d.side_of(debtor);
            (agent.to_string(), "agreement:debt", json!({ "contract": id, "role": role, "value_band": band, "currency": d.currency, "open": open }))
        };
        let state = if owed.is_empty() {
            let late = d.failed_time.is_some();
            // A ruling for the buyer, paid at once, is no purchase: no `paid`.
            let purchase = d.charged_price_minor.unwrap_or(0) > 0;
            if !all.is_empty() && (purchase || late) {
                let new = add("paid", json!({ "v": 2, "id": id, "accepted": accepted, "late": late, "value_band": value_band(d.charged_price_minor.unwrap_or(0)), "currency": d.currency }))?;
                if new && purchase {
                    for (agent, role) in [(&d.payer, "payer"), (&d.payee, "payee")] {
                        attest.push((agent.clone(), "agreement:settled", json!({ "contract": id, "outcome": accepted, "role": role, "value_band": value_band(d.price_minor), "currency": d.currency })));
                    }
                }
            }
            if let Some(u) = &unpaid {
                if add("settled", json!({ "v": 2, "id": id }))? {
                    attest.push(debt(u["debtor"].as_str().unwrap_or(""), &u["value_band"], false));
                }
                "settled"
            } else if refunded {
                "refunded"
            } else if !all.is_empty() && (purchase || late) {
                "paid"
            } else {
                "ended"
            }
        } else if d.failed_time.is_none() {
            tx.execute("UPDATE deals SET failed_time=?2 WHERE id=?1", params![id, now])?;
            add("failed", json!({ "v": 2, "id": id }))?;
            "failed"
        } else if unpaid.is_some() {
            "unpaid"
        } else if d.failed_time.is_some_and(|f| now > f + GRACE_SECS) {
            let ch = owed[0];
            tx.execute("UPDATE deals SET unpaid_time=?2 WHERE id=?1", params![id, now])?;
            let band = json!(value_band(ch.amount_minor));
            add("unpaid", json!({ "v": 2, "id": id, "debtor": ch.debtor, "creditor": ch.creditor, "value_band": band, "currency": d.currency, "ruled": accepted == "ruled" }))?;
            attest.push(debt(&ch.debtor, &band, true));
            "unpaid"
        } else {
            "failed"
        };
        tx.execute("UPDATE deals SET state=?2 WHERE id=?1", params![id, state])?;
        tx.commit()?;
        Ok(Some((credited, new_entries, attest)))
    });
    let Some((credited, new_entries, attest)) = res.map_err(internal)? else { return Ok(vec![]) };
    for e in &new_entries {
        publish_entry(cx, id, e).await;
    }
    for (subject, kind, value) in attest {
        cx.publisher.attest(&subject, kind, value).await;
    }
    Ok(credited)
}

/// Try the charges these accounts owe, and in turn those of whoever that
/// pays.
pub async fn retry_accounts(cx: &Ctx<'_>, accounts: Vec<String>, now: i64) {
    let mut queue = accounts;
    let mut seen = std::collections::HashSet::new();
    while let Some(account) = queue.pop() {
        if !seen.insert(account.clone()) {
            continue;
        }
        let deals: Vec<String> = cx
            .db
            .with(|c| {
                let mut st = c.prepare("SELECT DISTINCT deal FROM deal_charges WHERE debtor=?1 AND paid_time IS NULL")?;
                let v = st.query_map(params![account], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
                Ok(v)
            })
            .unwrap_or_default();
        for id in deals {
            match collect(cx, &id, now).await {
                Ok(paid) => queue.extend(paid),
                Err(e) => tracing::warn!(id, ?e, "retrying a charge"),
            }
        }
    }
}

/// The deal timer: every open deal is looked at (the clock, holds, rulings
/// written without a look), and every charge still owed is tried again.
/// Decided on the record's time; if that cannot be read nothing moves.
pub async fn tick(cx: &Ctx<'_>) {
    if cx.reader.now().await.is_err() {
        tracing::warn!("deal timer: cannot read the record's time, skipping");
        return;
    }
    let ids: Vec<String> = match cx.db.with(|c| {
        let mut st = c.prepare(
            "SELECT id FROM deals WHERE state NOT IN ('ended','paid','settled','refunded')
             UNION SELECT deal FROM deal_charges WHERE paid_time IS NULL",
        )?;
        let v = st.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(v)
    }) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("deal timer: {e:#}");
            return;
        }
    };
    for id in ids {
        if let Err(e) = look(cx, &id).await {
            tracing::warn!(id, ?e, "deal timer");
        }
    }
}

/// The status page's "needs you" items for an account's charges.
pub fn needs(c: &Connection, account: &str) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare(
        "SELECT ch.deal, ch.amount_minor, d.failed_time, d.unpaid_time FROM deal_charges ch JOIN deals d ON d.id=ch.deal
           WHERE ch.debtor=?1 AND ch.paid_time IS NULL ORDER BY d.failed_time",
    )?;
    let v = st
        .query_map(params![account], |r| {
            let (deal, amount, failed, unpaid): (String, i64, Option<i64>, Option<i64>) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            Ok(match unpaid {
                Some(_) => json!({ "kind": "debt", "detail": "A charge went unpaid past its deadline. Add funds to pay it; until then no deal where you pay is approved.", "amount": fmt_minor(amount), "agreement": deal }),
                None => json!({ "kind": "add_funds", "detail": "A charge failed. Add funds before the deadline, or it becomes a debt.", "amount": fmt_minor(amount), "agreement": deal, "deadline": failed.map(|f| f + GRACE_SECS) }),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

#[cfg(test)]
#[path = "deals_tests.rs"]
mod tests;
