//! Money committed to an agreement, and paying it out.
//!
//! A person's manager asks the paymaster to commit money to an agreement
//! (`commit`). The paymaster takes nothing on the manager's word except the
//! grant it presents: the contract, who the paying agent acts for and who is
//! to be paid are all read from the record.
//!
//! After that the paymaster is told to look (`look`), by anyone, with no
//! sign-in. It reads that one agreement and acts only on confirmed entries:
//! the payer's acknowledgement, a party's dispute, the named adjudicator's
//! ruling, or both parties asking for another adjudicator. An agreement
//! nobody finishes is split by the paymaster's own timer (`sweep_due`).
//!
//! A ruling says in public only who won. What to send where is in the copy
//! sealed to this paymaster's key (`chain::ruling`), which it opens and
//! checks against the public outcome before anything moves. A ruling it
//! cannot carry out moves nothing, and the agreement says why (`refused`).

use crate::accounts;
use crate::db::{self, Db, Receipt};
#[cfg(test)]
use crate::grant::caller;
use crate::grant::{refuse, Refusal};
use crate::verify::Verify;
use browserid_core::device::parse_money_minor;
use chain::agreement as record;
use chain::{ChainReader, ObjectView};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

/// What the paymaster writes to the record. Writing is best-effort and never
/// undoes a money move; a later `look` writes again what is missing.
#[async_trait::async_trait]
pub trait Publisher: Send + Sync {
    /// `committed { v, id }` under the paymaster's own place in the agreement.
    async fn committed(&self, id: &str);
    /// `settled { v, id, outcome }` under the same place. `outcome` is
    /// `acknowledged`, `ruled` or `abandoned`.
    async fn settled(&self, id: &str, outcome: &str);
    /// The attestations about both parties after a settlement. `outcome` is
    /// the detailed one (`ruled:split`); `price_minor`/`currency` feed the
    /// value band, never the amount; `parties` = (payer, payee), the agents.
    async fn attest_settled(&self, id: &str, parties: (&str, &str), outcome: &str, price_minor: i64, currency: &str);
    /// The paymaster's own entry saying it accepted another adjudicator, so a
    /// ruling by someone the proposal never named can be explained from the
    /// record alone.
    async fn adjudicator_replaced(&self, id: &str, from: &str, to: &str);
    /// An agreement-v2 entry (`approved`, `paid`, `failed`, `unpaid`,
    /// `settled`, `refunded`) under the paymaster's place, with its payload.
    async fn entry(&self, id: &str, entry: &str, payload: Value);
    /// One attestation (`agreement:settled`, `agreement:debt`) about `subject`.
    async fn attest(&self, subject: &str, kind: &str, value: Value);
}

/// Everything a call needs: the services it uses and this paymaster's own
/// facts.
pub struct Ctx<'a> {
    pub verify: &'a Verify,
    pub db: &'a Db,
    pub publisher: &'a dyn Publisher,
    pub reader: &'a dyn ChainReader,
    /// This paymaster's identity on the record.
    pub identity: &'a str,
    /// The one currency this deployment handles.
    pub currency: &'a str,
    /// The listed fee, in minor units.
    pub fee_minor: i64,
    /// How long the named adjudicator has to rule after a dispute before the
    /// parties may name another.
    pub ruling_window_secs: i64,
    /// The key this paymaster's copy of a ruling is sealed to.
    pub seal: &'a chain::seal::SealKey,
    /// How long a hold lasts, in seconds; 0 when holds are not offered.
    pub hold_secs: i64,
    /// The card fee taken from what a payee receives: fixed minor units plus
    /// basis points of the price charged.
    pub card_fee_fixed_minor: i64,
    pub card_fee_bps: i64,
    /// `deal_limit.base` in minor units.
    pub deal_limit_base_minor: i64,
}

#[derive(Debug, Clone)]
pub struct Agreement {
    pub id: String,
    /// `committed`, `disputed` or `settled`.
    pub state: String,
    /// The two agents the proposal names.
    pub payer: String,
    pub payee: String,
    /// Whose money: the person behind each agent's entry on the record.
    pub payer_account: String,
    pub payee_account: String,
    /// The manager that asked for the commit.
    #[allow(dead_code)]
    pub manager: String,
    /// The adjudicator the agreement currently names.
    pub adjudicator: String,
    pub price_minor: i64,
    pub paymaster_fee_minor: i64,
    pub adjudicator_fee_minor: i64,
    pub contribution_minor: i64,
    pub contribution_recipient: Option<String>,
    pub currency: String,
    /// This service's own clock at the commit: bookkeeping only.
    #[allow(dead_code)]
    pub committed_at: i64,
    /// The record's time at the commit. The agreement's length is measured
    /// from here, and the ceiling's windows run on it.
    pub committed_time: i64,
    /// The latest obligation deadline in the terms: a time on the record's
    /// clock, from the money part both parties committed to.
    pub latest_deadline_at: Option<i64>,
    /// The record's time of the first dispute entry. The adjudicator's ruling
    /// window runs from here.
    pub disputed_time: Option<i64>,
    #[allow(dead_code)]
    pub settled_at: Option<i64>,
    /// `acknowledged`, `abandoned`, or `ruled:<payee|payer|split>`.
    pub outcome: Option<String>,
    /// The ruling it settled on, as this paymaster read it: the opened
    /// plaintext of a sealed ruling, or a `v: 1` ruling as it was written.
    #[allow(dead_code)]
    pub ruling: Option<String>,
    /// Why the ruling on the record was not carried out, while that is so:
    /// `ruling_unreadable`, `ruling_commitment_mismatch`,
    /// `ruling_contradiction`, `ruling_does_not_add_up` or `ruling_invalid`.
    pub refused: Option<String>,
}

impl Agreement {
    pub fn total_minor(&self) -> i64 {
        self.price_minor + self.paymaster_fee_minor + self.adjudicator_fee_minor + self.contribution_minor
    }

    /// The outcome as the record and the public route give it:
    /// `acknowledged`, `ruled` or `abandoned`.
    pub fn public_outcome(&self) -> Option<&str> {
        self.outcome.as_deref().map(|o| o.split(':').next().unwrap_or(o))
    }
}

pub fn schema(c: &Connection) -> anyhow::Result<()> {
    // A database from before 2026-12-11 also has an `escrows` table. Nothing
    // reads it any more and it is left where it is.
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS agreements (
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
           contribution_minor INTEGER NOT NULL,
           contribution_recipient TEXT,
           currency TEXT NOT NULL,
           committed_at INTEGER NOT NULL,
           committed_time INTEGER NOT NULL,
           latest_deadline_at INTEGER,
           disputed_time INTEGER,
           settled_at INTEGER,
           outcome TEXT,
           ruling TEXT,
           refused TEXT
         );
         CREATE INDEX IF NOT EXISTS agreements_accounts ON agreements(payer_account, payee_account);
         CREATE INDEX IF NOT EXISTS agreements_ceiling_time ON agreements(payer_account, manager, committed_time);
         -- When each (account, manager) pair first committed: where that
         -- pair's ceiling windows start.
         CREATE TABLE IF NOT EXISTS ceilings (
           account TEXT NOT NULL,
           manager TEXT NOT NULL,
           first_commit_at INTEGER NOT NULL,
           PRIMARY KEY (account, manager)
         );",
    )?;
    // A database from before 2026-12-12 has no `refused` column.
    if c.prepare("SELECT refused FROM agreements LIMIT 0").is_err() {
        c.execute_batch("ALTER TABLE agreements ADD COLUMN refused TEXT")?;
    }
    Ok(())
}

const COLS: &str = "id, state, payer, payee, payer_account, payee_account, manager, adjudicator, price_minor, paymaster_fee_minor, adjudicator_fee_minor, contribution_minor, contribution_recipient, currency, committed_at, committed_time, latest_deadline_at, disputed_time, settled_at, outcome, ruling, refused";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Agreement> {
    Ok(Agreement {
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
        contribution_minor: r.get(11)?,
        contribution_recipient: r.get(12)?,
        currency: r.get(13)?,
        committed_at: r.get(14)?,
        committed_time: r.get(15)?,
        latest_deadline_at: r.get(16)?,
        disputed_time: r.get(17)?,
        settled_at: r.get(18)?,
        outcome: r.get(19)?,
        ruling: r.get(20)?,
        refused: r.get(21)?,
    })
}

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Agreement>> {
    Ok(c.query_row(&format!("SELECT {COLS} FROM agreements WHERE id=?1"), params![id], row).optional()?)
}

/// What `GET /api/agreements/<id>` says, and nothing more. `refused` is
/// there only while a ruling on the record is not being carried out.
pub fn public_view(e: &Agreement) -> Value {
    let mut v = json!({ "id": e.id, "state": e.state, "outcome": e.public_outcome() });
    if let Some(r) = &e.refused {
        v["refused"] = json!(r);
    }
    v
}

/// What a look answers: the state, and `refused` as in [`public_view`].
pub fn look_view(e: &Agreement) -> Value {
    let mut v = json!({ "state": e.state });
    if let Some(r) = &e.refused {
        v["refused"] = json!(r);
    }
    v
}

/// How much of its ceiling an (account, manager) pair has used in the current
/// window. Windows tile from the first time the pair committed, so a
/// re-issued grant does not start a new one. Everything committed in the
/// window counts, settled or refunded alike: the ceiling limits what is
/// committed, and a refund does not give the amount back. `now` and the
/// stored times are the record's clock, like every other window here.
pub fn ceiling_used(c: &Connection, account: &str, manager: &str, period: crate::grant::Period, now: i64) -> rusqlite::Result<i64> {
    Ok(ceiling_window(c, account, manager, period, now)?.0)
}

/// The same, with when the count starts again (`None`: no window, or the
/// pair has not committed yet, so no window has started).
pub fn ceiling_window(c: &Connection, account: &str, manager: &str, period: crate::grant::Period, now: i64) -> rusqlite::Result<(i64, Option<i64>)> {
    let first: Option<i64> = c
        .query_row("SELECT first_commit_at FROM ceilings WHERE account=?1 AND manager=?2", params![account, manager], |r| r.get(0))
        .optional()?;
    let Some(first) = first else { return Ok((0, None)) };
    let (from, next) = period.around(first, now);
    let used = c.query_row(
        "SELECT COALESCE(SUM(price_minor + paymaster_fee_minor + adjudicator_fee_minor + contribution_minor), 0)
           FROM agreements WHERE payer_account=?1 AND manager=?2 AND committed_time >= ?3",
        params![account, manager, from],
        |r| r.get(0),
    )?;
    Ok((used, next))
}

/// A money field: a decimal string, or `{ "amount": "50.00", "currency": … }`
/// (the terms' own shape).
pub(crate) fn money(v: &Value, what: &str) -> Result<i64, Refusal> {
    let s = v
        .as_str()
        .or_else(|| v.get("amount").and_then(|a| a.as_str()))
        .ok_or_else(|| refuse("bad_request", format!("{what} must be a decimal string or {{amount}}")))?;
    Ok(parse_money_minor(s).ok_or_else(|| refuse("bad_request", format!("{what} malformed")))? as i64)
}

/// The contribution's recipient can be paid here. The recipient the record
/// itself names (`/sys/contribution`, which only the system key writes) is
/// set up on first use: a fund has nobody to sign in for it, and the record
/// is the authority on who it is. Any other recipient must have set up an
/// account, as a payee does.
#[cfg(test)]
async fn recipient_payable(cx: &Ctx<'_>, c: &Value) -> Result<(), Refusal> {
    let Some(r) = c.get("recipient").and_then(|v| v.as_str()).filter(|r| !r.is_empty()) else {
        return Err(refuse("recipient_not_set_up", "the contribution names no recipient"));
    };
    if cx.db.with(|c| Ok(accounts::flags(c, r)?.can_be_paid)).map_err(internal)? {
        return Ok(());
    }
    let named = cx.reader.get_object("/sys/", "contribution").await.map_err(|e| record_unavailable(format!("/sys/contribution: {e}")))?;
    let is_the_records = named.is_some_and(|o| o.confirmed && o.value.get("recipient").and_then(|v| v.as_str()) == Some(r));
    if !is_the_records {
        return Err(refuse("recipient_not_set_up", format!("{r} cannot be paid here yet")));
    }
    cx.db.with(|c| Ok(accounts::set_flags(c, r, cx.currency, None, Some(true))?)).map_err(internal)?;
    Ok(())
}

pub(crate) fn record_unavailable(e: impl std::fmt::Display) -> Refusal {
    refuse("record_unavailable", e.to_string())
}

pub(crate) fn internal(e: impl std::fmt::Display) -> Refusal {
    refuse("internal", e.to_string())
}

/// An entry counts once the record has confirmed it, which also gives it a
/// place in the record's order and a time.
pub(crate) fn confirmed(o: &ObjectView) -> bool {
    o.confirmed && o.block.is_some() && o.time.is_some()
}

/// Every entry but the proposal says which agreement it is for.
pub(crate) fn cites(o: &ObjectView, id: &str) -> bool {
    o.value.get("id").and_then(|v| v.as_str()) == Some(id)
}

/// A party's evidence entry that counts: confirmed, for this agreement, and
/// saying it is by the identity the record attributes it to.
pub(crate) fn counts_as_evidence(o: &ObjectView, id: &str) -> bool {
    confirmed(o) && cites(o, id) && o.value.get("by").and_then(|v| v.as_str()) == Some(o.creator.as_str())
}

pub(crate) fn kind(o: &ObjectView) -> &str {
    o.value.get("kind").and_then(|v| v.as_str()).unwrap_or("")
}

#[derive(Deserialize, Default)]
pub struct OpenedTerms {
    /// The money part of the terms, opened (agreement-v1, "Terms"): `v`,
    /// `salt`, `price`, `fees`, `contribution`, `latest_deadline_at`. Ignored
    /// for a public proposal, whose terms are on the record.
    #[serde(default)]
    pub money: Value,
    /// The hash of the other part of the terms, which the paymaster never sees.
    #[serde(default)]
    pub rest_hash: Option<String>,
}

#[derive(Deserialize)]
pub struct CommitRequest {
    /// The manager's presentation of the person's grant.
    pub presentation: String,
    /// The agreement's id.
    pub agreement: String,
    #[serde(default)]
    pub terms: OpenedTerms,
}

/// A contract on the record (agreement-v1, "Acceptance"), naming this
/// paymaster.
pub(crate) struct Contract {
    pub proposal: ObjectView,
    pub acceptance: ObjectView,
    pub proposer: String,
    pub payer: String,
    pub payee: String,
    pub adjudicator: String,
    pub paymaster: String,
    /// Read from preconfirmed entries the record has not included yet.
    pub provisional: bool,
}

impl Contract {
    /// Check 3: the proposal names this paymaster.
    pub fn names(&self, me: &str) -> Result<(), Refusal> {
        if self.paymaster != me {
            return Err(refuse("wrong_paymaster", format!("the proposal names {}", self.paymaster)));
        }
        Ok(())
    }
    fn entry_of(&self, agent: &str) -> &ObjectView {
        if agent == self.proposer { &self.proposal } else { &self.acceptance }
    }
    /// The person behind the paying agent's entry.
    pub fn payer_person(&self) -> &str {
        self.entry_of(&self.payer).person()
    }
    pub fn payee_person(&self) -> &str {
        self.entry_of(&self.payee).person()
    }
}

/// Check 2 of a commit or an approval: a valid proposal and its acceptance,
/// both confirmed, the acceptance not before the proposal and not after it
/// expired. Each is read
/// only where its writer put it, attributed to that writer; the proposal's
/// payload hashes to the id.
pub(crate) async fn contract(cx: &Ctx<'_>, id: &str) -> Result<Contract, Refusal> {
    contract_with(cx, id, false).await
}

/// How long a node may take to land what it preconfirmed (the daemon's
/// `LAND_WITHIN_SECS`): a pending acceptance is taken only while the
/// proposal stays open at least this long.
pub(crate) const LAND_WITHIN_SECS: i64 = 600;

/// A pending entry: the daemon has accepted it and promised to land it
/// (a preconfirmation), but the record has not included it yet.
fn pending(o: &ObjectView) -> bool {
    !o.confirmed
}

/// [`contract`], or with `pending_ok` the same contract read from entries
/// the record's node has preconfirmed but not yet landed (`provisional`
/// set). Safe for an approval only: nobody hands over work until the deal
/// has landed (agreements 0.3.6), the paymaster's own `approved` entry
/// lands after the acceptance (one node lands writes in the order it
/// accepted them), and an approval whose acceptance never lands is ended
/// by the deal timer. The acceptance must still come before the proposal
/// expires, with the landing window to spare.
pub(crate) async fn contract_with(cx: &Ctx<'_>, id: &str, pending_ok: bool) -> Result<Contract, Refusal> {
    let counts = |o: &ObjectView| confirmed(o) || (pending_ok && pending(o));
    let proposal = record::find_proposal(cx.reader, id).await.map_err(record_unavailable)?
        .filter(|o| counts(o))
        .ok_or_else(|| refuse("no_contract", "no confirmed proposal on the record"))?;
    let p = &proposal.value;
    let field = |path: &str| p.pointer(path).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from).ok_or_else(|| refuse("no_contract", format!("the proposal has no {}", path.trim_start_matches('/').replace('/', "."))));
    let (proposer, acceptor) = (field("/parties/proposer")?, field("/parties/acceptor")?);
    let (payer, payee) = (field("/roles/payer")?, field("/roles/payee")?);
    let adjudicator = field("/adjudicator")?;
    let named_paymaster = field("/paymaster")?;
    if proposer == acceptor || !((payer == proposer && payee == acceptor) || (payer == acceptor && payee == proposer)) {
        return Err(refuse("no_contract", "the roles must be the two parties"));
    }
    let expires_at = p.get("expires_at").and_then(|v| v.as_i64()).ok_or_else(|| refuse("no_contract", "the proposal has no expires_at"))?;
    let acceptance = record::read_entry(cx.reader, id, &acceptor, "acceptance").await.map_err(record_unavailable)?
        .filter(|a| counts(a) && cites(a, id))
        .ok_or_else(|| refuse("no_contract", "no confirmed acceptance on the record"))?;
    let provisional = pending(&proposal) || pending(&acceptance);
    if provisional {
        // A confirmed acceptance of a pending proposal cannot be in order.
        if pending(&proposal) && !pending(&acceptance) {
            return Err(refuse("no_contract", "the acceptance is before the proposal"));
        }
        let now = cx.reader.now().await.map_err(|e| record_unavailable(format!("record time: {e}")))?;
        if now + LAND_WITHIN_SECS > expires_at {
            return Err(refuse("no_contract", "the acceptance is not on the record yet and the proposal expires too soon to rely on it; try again once it lands"));
        }
    } else {
        if acceptance.block < proposal.block {
            return Err(refuse("no_contract", "the acceptance is before the proposal"));
        }
        if acceptance.time.is_none_or(|t| t > expires_at) {
            return Err(refuse("no_contract", "the proposal had expired when it was accepted"));
        }
    }
    Ok(Contract { proposal, acceptance, proposer, payer, payee, adjudicator, paymaster: named_paymaster, provisional })
}

/// The money part this commit is for, tied to what both parties signed. For a
/// commitment proposal it is the caller's opened part, accepted only when it
/// and `rest_hash` hash to the proposal's commitment. For a public proposal it
/// is read from the terms on the record.
pub(crate) fn agreed_money(p: &Value, terms: &OpenedTerms) -> Result<Value, Refusal> {
    let money = if let Some(public) = p.get("terms").filter(|t| t.is_object()) {
        chain::terms::money_part(public)
    } else {
        let committed = p.get("commitment").and_then(|v| v.as_str()).ok_or_else(|| refuse("terms_mismatch", "the proposal carries neither terms nor a commitment"))?;
        let rest_hash = terms.rest_hash.as_deref().ok_or_else(|| refuse("bad_request", "terms.rest_hash required"))?;
        if !terms.money.is_object() {
            return Err(refuse("bad_request", "terms.money (the opened money part of the terms) required"));
        }
        if terms.money.get("salt").and_then(|s| s.as_str()).is_none_or(str::is_empty) {
            return Err(refuse("bad_request", "terms.money.salt required"));
        }
        if chain::terms::combine(&chain::terms::hash(&terms.money), rest_hash) != committed {
            return Err(refuse("terms_mismatch", "the money part does not match the proposal's commitment"));
        }
        terms.money.clone()
    };
    // Fees and contribution (and in v2 payment and schedule) are also in the
    // clear on the proposal, where a record policy can read them. They must
    // say the same thing.
    for k in ["fees", "contribution", "payment", "schedule"] {
        if let (Some(clear), Some(agreed)) = (p.get(k), money.get(k)) {
            if chain::terms::canonical(clear) != chain::terms::canonical(agreed) {
                return Err(refuse("terms_mismatch", format!("proposal.{k} differs from the terms")));
            }
        }
    }
    Ok(money)
}

/// Does a contribution, as declared, ask for anything? Used before the price
/// is known, so it errs towards yes.
#[cfg(test)]
fn contribution_declared(c: &Value) -> bool {
    let pct = c.get("percentage").is_some_and(|v| v.as_f64() != Some(0.0) && !v.is_null());
    let abs = c.get("amount").is_some_and(|v| !v.is_null() && money(v, "contribution.amount").ok() != Some(0));
    pct || abs
}

/// What `POST /api/commit` did until agreement-v2 retired escrow: commit the
/// payer's money to an agreement. The route now answers `escrow_retired`;
/// this stays so tests can make the v1 rows that still settle here.
#[cfg(test)]
pub async fn commit(cx: &Ctx<'_>, req: CommitRequest) -> Result<Agreement, Refusal> {
    let id = req.agreement.as_str();
    if !record::valid_id(id) {
        return Err(refuse("bad_request", "agreement"));
    }

    // 1. The grant: a presentation for this origin carrying pay:commit with a
    //    cap. The account is its grantor, the manager its grantee.
    let who = caller(cx.verify, &req.presentation).await.map_err(|e| refuse("no_grant", e))?;
    let ceiling = who.ceiling(crate::grant::COMMIT_SCOPE).map_err(|e| refuse("no_grant", e))?.ok_or_else(|| refuse("no_grant", "the grant carries no pay:commit"))?;
    let (account, manager) = (who.account, who.actor);

    // A repeat for an agreement already committed returns the first result
    // and charges nothing.
    if let Some(e) = cx.db.with(|c| get(c, id)).map_err(internal)? {
        if e.payer_account != account {
            return Err(refuse("not_your_agent", "this agreement is committed from another account"));
        }
        republish_missing(cx, &e).await;
        return Ok(e);
    }

    // 2–4. The contract, this paymaster, and the paying agent acting for
    //      this account.
    let k = contract(cx, id).await?;
    k.names(cx.identity)?;
    if k.payer_person() != account {
        return Err(refuse("not_your_agent", format!("{} does not act for {account}", k.payer)));
    }
    let (p, payer, payee, adjudicator) = (&k.proposal.value, k.payer.as_str(), k.payee.as_str(), k.adjudicator.as_str());

    // 5. Everyone who may be paid can be paid here.
    let payee_account = k.payee_person().to_string();
    let payable = |who: &str| cx.db.with(|c| Ok(accounts::flags(c, who)?.can_be_paid)).map_err(internal);
    if !payable(&payee_account)? {
        return Err(refuse("payee_not_set_up", format!("{payee_account} cannot be paid here yet")));
    }
    if !payable(adjudicator)? {
        return Err(refuse("adjudicator_not_set_up", format!("{adjudicator} cannot be paid here yet")));
    }
    // The contribution's amount needs the price, which is checked next. What
    // the proposal declares in the clear is enough to refuse here; the
    // amount itself is checked again below.
    let null = Value::Null;
    let declared = p.get("contribution").or_else(|| p.pointer("/terms/contribution")).unwrap_or(&null);
    if contribution_declared(declared) {
        recipient_payable(cx, declared).await?;
    }

    // 6. The money part is the one both parties signed, pays this
    //    paymaster's listed fee, and is in a currency it handles.
    let agreed = agreed_money(p, &req.terms)?;
    let agreed_price = agreed.get("price").unwrap_or(&null);
    let price = money(agreed_price, "price")?;
    if price <= 0 {
        return Err(refuse("bad_request", "price must be positive"));
    }
    let fees = agreed.get("fees").unwrap_or(&null);
    let paymaster_fee = fees.get("paymaster").map(|v| money(v, "fees.paymaster")).transpose()?.unwrap_or(0);
    let adjudicator_fee = fees.get("adjudicator").map(|v| money(v, "fees.adjudicator")).transpose()?.unwrap_or(0);
    let agreed_contribution = agreed.get("contribution").unwrap_or(&null);
    let contribution = contribution_minor(agreed_contribution, price)?;
    let contribution_recipient = agreed_contribution.get("recipient").and_then(|v| v.as_str()).filter(|r| !r.is_empty()).map(String::from);
    let latest_deadline_at = agreed.get("latest_deadline_at").and_then(|v| v.as_i64());
    if paymaster_fee < cx.fee_minor {
        return Err(refuse("fee_too_low", format!("this paymaster's fee is {}", crate::pay::fmt_minor(cx.fee_minor))));
    }
    if let Some(cur) = agreed_price.get("currency").and_then(|v| v.as_str()) {
        if cur != cx.currency {
            return Err(refuse("unsupported_currency", format!("the price is in {cur}")));
        }
    }
    if ceiling.currency != cx.currency {
        return Err(refuse("unsupported_currency", format!("the ceiling is in {}", ceiling.currency)));
    }
    if contribution > 0 {
        recipient_payable(cx, agreed_contribution).await?;
    }
    let total = price + paymaster_fee + adjudicator_fee + contribution;

    // The record's time at the commit: the agreement's length, and so its
    // backstop, is measured from here, and the ceiling's window is found
    // with it. A paymaster that cannot read it does not commit.
    let committed_time = cx.reader.now().await.map_err(|e| record_unavailable(format!("record time: {e}")))?;

    let committed = cx
        .db
        .with(|c| {
            let tx = c.transaction()?;
            // Two calls racing: the second finds the first's row.
            if let Some(e) = get(&tx, id)? {
                return Ok(if e.payer_account == account { Ok((e, false)) } else { Err(refuse("not_your_agent", "this agreement is committed from another account")) });
            }
            // 7. The ceiling, for this (account, manager) pair. Inside the
            //    transaction, so two commits cannot both read a stale total.
            let used = ceiling_used(&tx, &account, &manager, ceiling.period, committed_time)?;
            if used + total > ceiling.cap_minor {
                let fm = crate::pay::fmt_minor;
                return Ok(Err(refuse("over_ceiling", format!(
                    "{} is more than the {} left of the {} ceiling ({} committed in this window)",
                    fm(total), fm((ceiling.cap_minor - used).max(0)), fm(ceiling.cap_minor), fm(used)
                ))));
            }
            // 8. The charge. In this stage that is a debit of test credit.
            if !accounts::flags(&tx, &account)?.can_pay {
                return Ok(Err(refuse("payment_failed", format!("{account} has not set up paying from this account"))));
            }
            let reference = format!("escrow:{id}");
            if Db::adjust(&tx, &account, cx.currency, -total, "escrow_lock", Some(&reference)).is_err() {
                return Ok(Err(refuse("payment_failed", "the account does not cover it")));
            }
            tx.execute("INSERT OR IGNORE INTO ceilings(account, manager, first_commit_at) VALUES(?1, ?2, ?3)", params![account, manager, committed_time])?;
            tx.execute(
                "INSERT INTO agreements(id, state, payer, payee, payer_account, payee_account, manager, adjudicator, price_minor, paymaster_fee_minor, adjudicator_fee_minor, contribution_minor, contribution_recipient, currency, committed_at, committed_time, latest_deadline_at)
                 VALUES(?1,'committed',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![id, payer, payee, account, payee_account, manager, adjudicator, price, paymaster_fee, adjudicator_fee, contribution, contribution_recipient, cx.currency, db::now(), committed_time, latest_deadline_at],
            )?;
            Db::insert_receipt(
                &tx,
                &Receipt { id: reference, kind: "escrow:commit".into(), grantor: account.clone(), grantee: manager.clone(), warrant_key: None, amount_minor: total, currency: cx.currency.into(), payee: Some(payee_account.clone()), memo: Some(id.to_string()), at: db::now() },
            )?;
            let e = get(&tx, id)?.expect("just inserted");
            tx.commit()?;
            Ok(Ok((e, true)))
        })
        .map_err(internal)??;
    let (e, new) = committed;
    if new {
        cx.publisher.committed(id).await;
    }
    Ok(e)
}

/// Write again whichever of the paymaster's own entries the record does not
/// have. Writing is best-effort, so the first attempt may have been lost;
/// the readers of `committed` and `settled` have no other way to learn of
/// them.
async fn republish_missing(cx: &Ctx<'_>, e: &Agreement) {
    if cx.identity.is_empty() {
        return;
    }
    let missing = |entry: &'static str| async move { matches!(record::read_entry(cx.reader, &e.id, cx.identity, entry).await, Ok(None)) };
    if missing("committed").await {
        cx.publisher.committed(&e.id).await;
    }
    if let Some(outcome) = e.public_outcome() {
        if missing("settled").await {
            cx.publisher.settled(&e.id, outcome).await;
        }
    }
}

/// `POST /api/agreements/<id>/look`: read one agreement on the record and act
/// on what is there.
///
/// The call carries no authority. Everything acted on is a confirmed entry
/// read at its writer's own path, so anyone may ask and asking twice changes
/// nothing. An id the paymaster has committed nothing to is refused without
/// a read.
pub async fn look(cx: &Ctx<'_>, id: &str) -> Result<Agreement, Refusal> {
    let known = || cx.db.with(|c| get(c, id)).map_err(internal)?.ok_or_else(|| refuse("not_found", id));
    let mut e = known()?;
    republish_missing(cx, &e).await;
    // At most twice: a second pass reads the new adjudicator's path after a
    // replacement.
    for _ in 0..2 {
        if e.state == "settled" {
            return Ok(e);
        }
        // The parties' evidence: each one's own entries, in the record's order.
        let evidence: Vec<ObjectView> = record::read_evidence(cx.reader, id, &[&e.payer, &e.payee]).await.map_err(record_unavailable)?
            .into_iter()
            .filter(|o| counts_as_evidence(o, id))
            .collect();
        let dispute = evidence.iter().find(|o| kind(o) == "dispute");
        let acknowledgement = evidence.iter().find(|o| kind(o) == "acknowledgement" && o.creator == e.payer);
        // A ruling counts when the adjudicator the agreement currently names
        // wrote it at its own path, later in the record's order than a
        // party's dispute.
        let ruling = record::read_entry(cx.reader, id, &e.adjudicator, "ruling").await.map_err(record_unavailable)?
            .filter(|r| confirmed(r) && cites(r, id))
            .filter(|r| dispute.is_some_and(|d| r.block > d.block));

        // A dispute by either party: keep holding, and note the record's
        // time of the entry. The adjudicator's window runs from it.
        if let (Some(d), "committed") = (dispute, e.state.as_str()) {
            cx.db.with(|c| {
                c.execute("UPDATE agreements SET state='disputed', disputed_time=?2 WHERE id=?1 AND state='committed'", params![id, d.time])?;
                Ok(())
            })
            .map_err(internal)?;
            e = known()?;
        }

        // Whichever of the payer's acknowledgement and the ruling comes first
        // in the record's order decides. An acknowledgement after a dispute
        // still settles as acknowledged.
        let ack_first = match (acknowledgement, &ruling) {
            (Some(a), Some(r)) => a.block <= r.block,
            (Some(_), None) => true,
            _ => false,
        };
        if ack_first {
            let settled = settle(cx.db, id, |e| {
                Ok(Settlement { to_payee: e.price_minor, to_payer: e.adjudicator_fee_minor, to_adjudicator: 0, outcome: "acknowledged".into(), ruling: None })
            })?;
            return Ok(after_settling(cx, settled).await);
        }
        if let Some(r) = &ruling {
            if e.state != "disputed" {
                return Ok(e);
            }
            let by = e.adjudicator.clone();
            match settle(cx.db, id, |e| {
                // The adjudicator may have been replaced since the ruling was read.
                if e.adjudicator != by {
                    return Err(refuse("bad_state", "the adjudicator changed"));
                }
                ruled(e, &r.value, cx.seal)
            }) {
                Ok(settled) => return Ok(after_settling(cx, settled).await),
                Err(x) if x.error == "bad_state" => return known(),
                // A ruling that cannot be carried out moves nothing. The
                // agreement says why, where both parties can see it, until a
                // ruling that can be carried out replaces it. Meanwhile it
                // counts as no ruling: the parties may name another
                // adjudicator, below.
                Err(x) if x.error.starts_with("ruling_") => {
                    tracing::warn!(id, error = x.error, detail = ?x.detail, "ruling on the record not carried out");
                    cx.db.with(|c| {
                        c.execute("UPDATE agreements SET refused=?2 WHERE id=?1 AND state='disputed'", params![id, x.error])?;
                        Ok(())
                    })
                    .map_err(internal)?;
                    e = known()?;
                }
                Err(x) => return Err(x),
            }
        }

        // No ruling. Once the adjudicator's window has run out on the
        // record's clock, both parties naming the same other adjudicator
        // replaces it.
        if e.state != "disputed" || !replace_adjudicator(cx, &e, &evidence).await? {
            return Ok(e);
        }
        e = known()?;
    }
    Ok(e)
}

/// Publish what a settlement needs on the record.
async fn after_settling(cx: &Ctx<'_>, (e, new): (Agreement, bool)) -> Agreement {
    if new {
        if let (Some(public), Some(detailed)) = (e.public_outcome(), e.outcome.as_deref()) {
            cx.publisher.settled(&e.id, public).await;
            cx.publisher.attest_settled(&e.id, (&e.payer, &e.payee), detailed, e.price_minor, &e.currency).await;
        }
    }
    e
}

/// The payout a ruling asks for.
///
/// A sealed ruling (`v: 2`) says in public only who won. What to pay is in
/// the copy sealed to this paymaster: it is opened, checked against the
/// commitment on the record and against the public outcome, and a split
/// must add up to the price held. A `v: 1` ruling, written in the clear
/// before 2026-12-12, is read as it is. Every refusal is `ruling_…`, and
/// moves nothing.
fn ruled(e: &Agreement, entry: &Value, seal: &chain::seal::SealKey) -> Result<Settlement, Refusal> {
    let opened;
    let ruling = if chain::ruling::is_sealed(entry) {
        opened = chain::ruling::open(entry, &e.id, chain::ruling::Copy::Paymaster, seal).map_err(|r| refuse(r.code, r.detail))?;
        &opened
    } else {
        entry
    };
    let invalid = if chain::ruling::is_sealed(entry) { "ruling_does_not_add_up" } else { "ruling_invalid" };
    let outcome = ruling.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    let (to_payee, to_payer) = match outcome {
        "payee" => (e.price_minor, 0),
        "payer" => (0, e.price_minor),
        "split" => {
            let amount = |k: &str| ruling.pointer(&format!("/split/{k}")).and_then(|v| money(v, k).ok()).ok_or_else(|| refuse(invalid, format!("split.{k} is not an amount")));
            let (a, b) = (amount("payee")?, amount("payer")?);
            if a + b != e.price_minor {
                return Err(refuse(invalid, "the split does not add up to the price held"));
            }
            (a, b)
        }
        _ => return Err(refuse("ruling_invalid", "outcome")),
    };
    // The adjudicator's fee comes out of what was committed by default. The
    // payer funded it at the commit, so "payer" is the same as "escrow";
    // "payee" shifts it onto the payee's share (never beyond that share),
    // returning the same amount to the payer. A payee with a zero share pays
    // nothing and the fee stays as committed.
    let fee_minor = e.adjudicator_fee_minor;
    let (to_payee, to_payer) = match ruling.get("fee").and_then(|v| v.as_str()).unwrap_or("escrow") {
        "payee" => {
            let x = fee_minor.min(to_payee);
            (to_payee - x, to_payer + x)
        }
        _ => (to_payee, to_payer),
    };
    Ok(Settlement { to_payee, to_payer, to_adjudicator: fee_minor, outcome: format!("ruled:{outcome}"), ruling: Some(ruling.to_string()) })
}

/// Replace an adjudicator that never ruled. `Ok(true)` when it was replaced.
///
/// Both parties must have posted a `replace_adjudicator` entry naming the
/// SAME identity: neither side can pick a friendlier adjudicator alone. The
/// ruling window must have run out first, on the record's clock, so a slow
/// adjudicator is not swapped out by an impatient party. The new one must be
/// payable here, as the first had to be at the commit.
///
/// The adjudicator's fee follows whoever rules: the row's `adjudicator` is
/// who a ruling is read from and who is paid.
async fn replace_adjudicator(cx: &Ctx<'_>, e: &Agreement, evidence: &[ObjectView]) -> Result<bool, Refusal> {
    let nomination = |who: &str| -> Option<String> {
        evidence
            .iter()
            .filter(|o| o.creator == who && kind(o) == "replace_adjudicator")
            .filter_map(|o| o.value.get("adjudicator").and_then(|v| v.as_str()).map(String::from))
            .next_back()
    };
    let (Some(a), Some(b)) = (nomination(&e.payer), nomination(&e.payee)) else { return Ok(false) };
    if a != b || a == e.adjudicator || a.is_empty() || a.contains('/') {
        return Ok(false);
    }
    let Some(disputed_time) = e.disputed_time else { return Ok(false) };
    // Fail closed when the record's time cannot be read.
    let record_now = cx.reader.now().await.map_err(|x| record_unavailable(format!("record time: {x}")))?;
    if record_now <= disputed_time + cx.ruling_window_secs {
        return Ok(false);
    }
    if !cx.db.with(|c| Ok(accounts::flags(c, &a)?.can_be_paid)).map_err(internal)? {
        tracing::warn!(id = e.id, adjudicator = a, "replacement adjudicator cannot be paid here; not replaced");
        return Ok(false);
    }
    let changed = cx
        .db
        .with(|c| Ok(c.execute("UPDATE agreements SET adjudicator=?2, refused=NULL WHERE id=?1 AND state='disputed' AND adjudicator=?3", params![e.id, a, e.adjudicator])?))
        .map_err(internal)?;
    if changed == 1 {
        cx.publisher.adjudicator_replaced(&e.id, &e.adjudicator, &a).await;
    }
    Ok(changed == 1)
}

struct Settlement {
    to_payee: i64,
    to_payer: i64,
    to_adjudicator: i64,
    outcome: String,
    ruling: Option<String>,
}

/// Pay an agreement out, once. Returns the agreement and whether this call
/// settled it (`false`: it was settled already, and nothing moved).
fn settle(db: &Db, id: &str, decide: impl FnOnce(&Agreement) -> Result<Settlement, Refusal>) -> Result<(Agreement, bool), Refusal> {
    let now = db::now();
    db.with(|c| {
        let tx = c.transaction()?;
        let Some(e) = get(&tx, id)? else { return Ok(Err(refuse("not_found", id))) };
        if e.state == "settled" {
            return Ok(Ok((e, false)));
        }
        let s = match decide(&e) {
            Ok(s) => s,
            Err(x) => return Ok(Err(x)),
        };
        let paid = s.to_payee + s.to_payer + s.to_adjudicator + e.paymaster_fee_minor + e.contribution_minor;
        anyhow::ensure!(paid == e.total_minor(), "settlement does not balance: {paid} vs {}", e.total_minor());
        let reference = format!("escrow:{id}");
        let cur = e.currency.clone();
        let pay_out = |to: &str, amt: i64, kind: &str| -> anyhow::Result<()> {
            if amt > 0 {
                Db::adjust(&tx, to, &cur, amt, kind, Some(&reference))?;
            }
            Ok(())
        };
        pay_out(&e.payee_account, s.to_payee, "escrow_release")?;
        pay_out(&e.payer_account, s.to_payer, "escrow_refund")?;
        pay_out(&e.adjudicator, s.to_adjudicator, "adjudicator_fee")?;
        pay_out("paymaster", e.paymaster_fee_minor, "paymaster_fee")?;
        if let Some(r) = &e.contribution_recipient {
            pay_out(r, e.contribution_minor, "contribution")?;
        }
        tx.execute("UPDATE agreements SET state='settled', settled_at=?2, outcome=?3, ruling=?4, refused=NULL WHERE id=?1", params![id, now, s.outcome, s.ruling])?;
        Db::insert_receipt(
            &tx,
            &Receipt { id: format!("{reference}:settle"), kind: format!("escrow:{}", s.outcome), grantor: e.payer_account.clone(), grantee: e.payer.clone(), warrant_key: None, amount_minor: s.to_payee, currency: cur, payee: Some(e.payee_account.clone()), memo: Some(id.to_string()), at: now },
        )?;
        let e = get(&tx, id)?.expect("exists");
        tx.commit()?;
        Ok(Ok((e, true)))
    })
    .map_err(internal)?
}

/// The abandonment backstop: how long committed money may sit after the
/// agreement's clock ran out with neither party doing anything, before it is
/// split 50/50.
///
/// Scales with the agreement (twice its delivery time) because a long job
/// deserves a long grace, but bounded at both ends. The FLOOR matters because a
/// six-minute agreement must not get a six-minute backstop; the CEILING because
/// the paymaster is carrying the funds and the risk the whole time.
///
/// 50/50 rather than a refund, deliberately. A refund would mean "take the work,
/// go quiet, get your money back" — the stalling payoff this protocol keeps
/// removing. An arbitrary split denies BOTH sides a win for disappearing, which
/// is the property that matters when it fires with nobody watching.
const BACKSTOP_FLOOR_SECS: i64 = 86_400;
const BACKSTOP_CEILING_SECS: i64 = 30 * 86_400;

/// When the backstop falls due for an agreement, or `None` when it cannot.
///
/// Returns `None` for anything DISPUTED: a dispute pauses this entirely. Without
/// that, attacking the adjudicator would be a strategy — stall the ruling, let
/// this expire, collect half of what you were going to lose outright.
pub fn backstop_due(e: &Agreement) -> Option<i64> {
    if e.state != "committed" {
        return None;
    }
    // When the agreement's own clock ran out: its latest deadline, or with no
    // deadline the record's time at the commit. Its length is the span
    // between the two, both times on the record's clock.
    let expired_at = e.latest_deadline_at.unwrap_or(e.committed_time);
    let agreement_secs = (expired_at - e.committed_time).max(0);
    let window = (2 * agreement_secs).clamp(BACKSTOP_FLOOR_SECS, BACKSTOP_CEILING_SECS);
    Some(expired_at + window)
}

/// Split an abandoned agreement 50/50.
///
/// Nobody is wronged by this — both parties had an exit and neither took it —
/// but the paymaster cannot carry the funds for ever. This is the ONLY place
/// money moves without an entry on the record asking for it, which is why it
/// is the most conservative clock in the system and why a dispute suspends it
/// outright.
///
/// The non-price parts follow the ordinary settlement shape: the paymaster fee
/// is earned (it did hold the funds), the adjudicator fee is refunded because
/// nobody adjudicated, the contribution is paid because it is a term of the
/// agreement. Only the PRICE is split.
async fn split_abandoned(cx: &Ctx<'_>, id: &str) -> Result<Agreement, Refusal> {
    let settled = settle(cx.db, id, |e| {
        if e.state != "committed" {
            return Err(refuse("bad_state", e.state.clone()));
        }
        let half = e.price_minor / 2;
        Ok(Settlement {
            to_payee: half,
            // Odd pennies and the unused adjudicator fee go back to the payer,
            // whose money it was.
            to_payer: (e.price_minor - half) + e.adjudicator_fee_minor,
            to_adjudicator: 0,
            outcome: "abandoned".into(),
            ruling: None,
        })
    })?;
    Ok(after_settling(cx, settled).await)
}

/// Split every agreement whose backstop has fallen due. Runs on the
/// paymaster's own timer, over its own table.
///
/// The clock is measured from the agreement's own latest deadline, which is the
/// LAST moment the delivery clock could have expired — an early delivery pulls
/// it in, so using the deadline always errs late. That is the right direction
/// for the one mechanism here that moves money with nobody asking.
///
/// What is due is decided by the RECORD's current time, never this service's
/// own clock; if that cannot be read nothing is split. Before splitting, the
/// agreement is looked at once more, so an acknowledgement or a dispute that
/// is on the record but that nobody told the paymaster about still counts.
///
/// Returns the ids split, for logging.
pub async fn sweep_due(cx: &Ctx<'_>) -> Vec<String> {
    let now = match cx.reader.now().await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("abandonment sweep: cannot read the record's time, skipping: {e}");
            return vec![];
        }
    };
    let ids: Vec<String> = match cx.db.with(|c| {
        let mut st = c.prepare("SELECT id FROM agreements WHERE state='committed'")?;
        let v = st.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(v)
    }) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("abandonment sweep: {e:#}");
            return vec![];
        }
    };
    let mut swept = Vec::new();
    for id in ids {
        let Ok(Some(e)) = cx.db.with(|c| get(c, &id)) else { continue };
        if !backstop_due(&e).is_some_and(|due| now > due) {
            continue;
        }
        match look(cx, &id).await {
            Ok(e) if e.state == "committed" => {}
            Ok(_) => continue,
            Err(err) => {
                tracing::warn!(id, ?err, "abandonment sweep: could not read the agreement, leaving it");
                continue;
            }
        }
        match split_abandoned(cx, &id).await {
            Ok(_) => {
                tracing::warn!(id, "abandoned agreement split 50/50: neither party acted");
                swept.push(id);
            }
            Err(err) => tracing::error!(id, ?err, "abandonment sweep failed"),
        }
    }
    swept
}

/// The contribution in minor units, for a price in minor units.
///
/// `fn` combines the two operands — `max` (the usual floor: "1bp, or at least a
/// cent"), `min` (a ceiling on both) — and is REQUIRED when both are present:
/// guessing would silently charge the wrong party. A single operand needs no
/// `fn`. A malformed contribution is a refusal, never a silent zero: charging
/// nothing because a field did not parse is exactly the failure a chain-enforced
/// floor exists to prevent.
///
/// The chain policy bounds the *declared* operands (see the root policy in
/// `crates/genesis`); this is the arithmetic the policy deliberately cannot do,
/// because it needs the price, which is sealed in commitment mode.
pub fn contribution_minor(c: &Value, price_minor: i64) -> Result<i64, Refusal> {
    let pct = match c.get("percentage") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let p = v.as_f64().filter(|p| p.is_finite() && *p >= 0.0)
                .ok_or_else(|| refuse("bad_request", "contribution.percentage must be a non-negative number"))?;
            Some(((price_minor as f64) * p / 100.0).ceil() as i64)
        }
    };
    let abs = match c.get("amount") {
        None | Some(Value::Null) => None,
        Some(v) => Some(money(v, "contribution.amount")?),
    };
    match (abs, pct) {
        (None, None) => Ok(0),
        (Some(a), None) => Ok(a),
        (None, Some(p)) => Ok(p),
        (Some(a), Some(p)) => match c.get("fn").and_then(|v| v.as_str()) {
            Some("max") => Ok(a.max(p)),
            Some("min") => Ok(a.min(p)),
            _ => Err(refuse(
                "bad_request",
                "contribution carries both amount and percentage; fn must be \"max\" or \"min\"",
            )),
        },
    }
}

#[cfg(test)]
#[path = "agreements_tests.rs"]
pub(crate) mod tests;
