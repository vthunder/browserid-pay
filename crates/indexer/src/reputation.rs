//! The scorecard — `browserid-pay-reputation-v3`, one indexer's view
//! (docs/plans/2026-09-16-reputation-design-draft.md, "The scorecard").
//!
//! v3 (2026-12-15): agreement.v2 deals, paid at completion. A v2 deal counts
//! once the paymaster's `paid` is on the record (however it was accepted,
//! a ruling included), once a ruling went to the payer (nothing will be
//! charged), and, for the seller, once a round missed its delivery, which
//! counts like a ruling against the seller. Paying late (a `failed` before
//! `paid`) still completes the deal but costs 0.1 promptness each (floor 0);
//! each open debt (the paymaster's `unpaid` with no `settled`, the subject's
//! account the debtor) multiplies the score by 0.3. v1 (escrow) deals count
//! as they did. The `headline` is the short form: deals completed, the share
//! paid on time as the payer, and the most frequent value band.
//!
//! v2 (2026-12-12): a ruling's reasons and amounts are sealed, so a ruling
//! counts by its public outcome alone. `payee` or `payer` is a ruling for
//! one side and against the other; `split` is neither. Nothing is read from
//! a ruling's amounts or findings, and the v1 promptness component (late or
//! partial findings) is gone.
//!
//! Everything here is computed from public, attributed objects; the card
//! carries the references behind every number and is signed by this
//! indexer's key so a consumer can hold it to its published view. Scores
//! live off chain and are subjective: another indexer may weigh the same
//! facts differently.
//!
//! Wording rule: the "grantor" a party's entry was written under is the
//! CONTROLLING ACCOUNT behind an agent — never "the human" (an agent that
//! writes in its own name is its own account). Accounts are cheap to mint;
//! nothing here is sybil-proof. The one thing the grantor buys us is refusing
//! to count an agreement an account made with itself.

use crate::index::{norm, Agreement, Attestation, Index};
use anyhow::Result;
use base64::Engine;
use browserid_core::KeyPair;
use serde_json::{json, Value};

pub const FORMULA: &str = "browserid-pay-reputation-v3";
/// Tenure is the time since the subject's first proposal landed in the
/// record, as a share of 90 days (in seconds).
pub const SECS_90_DAYS: f64 = 7_776_000.0;
/// A ruling that awarded this side at least this share counts as "mostly for".
const MOSTLY_FOR: f64 = 0.8;
/// … and below this share counts as a ruling against.
const AGAINST_BELOW: f64 = 0.5;
/// What each late payment costs the promptness component.
const LATE_COST: f64 = 0.1;
/// The score is multiplied by this once per open debt.
const DEBT_FACTOR: f64 = 0.3;
/// The value bands, smallest first (the paymaster's `value_band`).
const BANDS: [&str; 5] = ["lt10", "10-100", "100-1k", "1k-10k", "gte10k"];

/// Which side of an agreement the subject is on, and whether the agreement
/// counts (money was committed, two distinct controlling accounts).
#[derive(Debug, Clone, serde::Serialize)]
pub struct Input {
    pub id: String,
    pub state: String,
    pub role: String,
    pub counterparty: String,
    pub my_grantor: Option<String>,
    pub counterparty_grantor: Option<String>,
    pub counted: bool,
    pub why_not_counted: Option<&'static str>,
    pub outcome: Option<String>,
    /// On a ruling for one side: 1 when it was this side, 0 when it was the
    /// other. `None` on a `split` (how it was divided is not public) and
    /// when there was no ruling.
    pub share: Option<f64>,
    /// On a ruled dispute raised against this side: whether its `response`
    /// landed by `respond_by`. `None` when that question does not arise.
    pub responded: Option<bool>,
    pub reveals_matched: Option<bool>,
    /// The agreement's version: 1 (escrow) or 2 (paid at completion).
    pub version: u64,
    /// v2, as the payer, once paid: whether a `failed` came first.
    pub paid_late: Option<bool>,
    /// v2: the paymaster's `unpaid` names this side's account as debtor
    /// and no `settled` has followed.
    pub open_debt: bool,
    /// v2, as the payee: a round missed its delivery.
    pub missed_delivery: bool,
    /// The deal's value band: v2, from the paymaster's `paid` (else
    /// `unpaid`) entry; v1, from its `agreement:settled` attestation when
    /// that still names this deal (it is rewritten on each deal).
    pub value_band: Option<String>,
    /// A starter deal: the other side is a house buyer that gives new
    /// sellers a small paid job (Dulybound Starter). Shown, never counted,
    /// so it cannot pad a rating.
    pub starter: bool,
    pub references: Vec<crate::index::Reference>,
}

/// The house buyers whose deals are starter deals (`INDEX_STARTER_IDENTITIES`,
/// comma-separated identities or the accounts that control them).
pub fn is_starter(who: &str) -> bool {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let mut list: Vec<String> =
            std::env::var("INDEX_STARTER_IDENTITIES").unwrap_or_default().split(',').map(|s| norm(s.trim())).filter(|s| !s.is_empty()).collect();
        if cfg!(test) {
            list.push("starter@house.test".into());
        }
        list
    })
    .iter()
    .any(|s| s == &norm(who))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Components {
    pub completion: f64,
    pub dispute_record: f64,
    pub responsiveness: f64,
    pub promptness: f64,
    pub tenure: f64,
}

/// The `alg` a scorecard key file must carry.
const KEY_FILE_ALG: &str = "mldsa44";

pub struct Signer {
    key: KeyPair,
}

impl Signer {
    /// Load (or generate) the indexer's ML-DSA-44 key at `path`. A key file
    /// from before protocol v2 holds an Ed25519 seed; it is replaced.
    pub fn load_or_create(path: &std::path::Path) -> Result<Self> {
        let existing = std::fs::read_to_string(path).ok().map(|t| serde_json::from_str::<Value>(&t)).transpose()?;
        if existing.as_ref().is_some_and(|v| v["alg"] != KEY_FILE_ALG) {
            tracing::warn!(path = %path.display(), "scorecard key file is not {KEY_FILE_ALG}; generating a new key");
        }
        if let Some(v) = existing.filter(|v| v["alg"] == KEY_FILE_ALG) {
            let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(v["seed"].as_str().unwrap_or(""))?;
            return Ok(Self { key: KeyPair::from_seed(&seed)? });
        }
        let key = KeyPair::generate();
        let seed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.secret_bytes());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string(&json!({ "alg": KEY_FILE_ALG, "seed": seed }))?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self { key })
    }

    pub fn from_key(key: KeyPair) -> Self {
        Self { key }
    }

    /// The signing key as a typed key (`mldsa44:<base64url>`).
    pub fn public_key(&self) -> String {
        self.key.public_key().to_typed()
    }

    pub fn key_id(&self) -> String {
        self.key.public_key().key_id()
    }

    /// Compact JWS over the canonical JSON of `card`.
    pub fn sign(&self, card: &Value) -> String {
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let header = b64(json!({ "alg": self.key.public_key().algorithm().jws_alg(), "typ": "browserid-pay-reputation-card", "kid": self.key.public_key().key_id() }).to_string().as_bytes());
        let payload = b64(canonical(card).as_bytes());
        let signing_input = format!("{header}.{payload}");
        let sig = self.key.sign(signing_input.as_bytes());
        format!("{signing_input}.{}", b64(&sig))
    }
}

/// Verify a card's signature against the indexer's public key (for tests and
/// consumers): the JWS payload must equal the canonical JSON of the card
/// without its `signature`.
pub fn verify(card: &Value, public_key: &str) -> bool {
    let Some(jws) = card.get("signature").and_then(|s| s.as_str()) else { return false };
    let mut parts = jws.split('.');
    let (Some(h), Some(p), Some(s)) = (parts.next(), parts.next(), parts.next()) else { return false };
    let dec = |x: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(x).ok();
    let (Some(pb), Some(sb)) = (dec(p), dec(s)) else { return false };
    let mut unsigned = card.clone();
    unsigned.as_object_mut().map(|m| m.remove("signature"));
    if pb != canonical(&unsigned).as_bytes() {
        return false;
    }
    let Ok(pk) = browserid_core::PublicKey::parse(public_key) else { return false };
    // The key fixes the algorithm; the header must agree with it and is
    // never what selects it.
    let header_alg = dec(h).and_then(|hb| serde_json::from_slice::<Value>(&hb).ok()).and_then(|v| v["alg"].as_str().map(str::to_string));
    if header_alg.as_deref() != Some(pk.algorithm().jws_alg()) {
        return false;
    }
    pk.verify(format!("{h}.{p}").as_bytes(), &sb).is_ok()
}

/// Canonical JSON (JCS-style): keys sorted, no whitespace, and numbers in
/// the shortest round-trip form a JavaScript `JSON.stringify` would produce —
/// integral values print without a fractional part — so a consumer that
/// parses the card and re-serializes it reaches the same bytes.
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => serde_json::to_string(other).unwrap(),
    }
}

/// Classify one agreement from the subject's point of view. `subject_is_grantor`
/// aggregates: the subject is an account and "my side" is whichever agent it
/// controls.
fn classify(a: &Agreement, subject: &str, ruled_att: Option<&Attestation>, settled_att: Option<&Attestation>) -> Option<Input> {
    let (role, me, other, my_grantor, other_grantor) = if a.payer == subject || a.proposer_grantor.as_deref() == Some(subject) && a.proposer == a.payer || a.acceptor_grantor.as_deref() == Some(subject) && a.acceptor == a.payer {
        let (mg, og) = if a.proposer == a.payer { (&a.proposer_grantor, &a.acceptor_grantor) } else { (&a.acceptor_grantor, &a.proposer_grantor) };
        ("payer", &a.payer, &a.payee, mg, og)
    } else if a.payee == subject || a.proposer_grantor.as_deref() == Some(subject) && a.proposer == a.payee || a.acceptor_grantor.as_deref() == Some(subject) && a.acceptor == a.payee {
        let (mg, og) = if a.proposer == a.payee { (&a.proposer_grantor, &a.acceptor_grantor) } else { (&a.acceptor_grantor, &a.proposer_grantor) };
        ("payee", &a.payee, &a.payer, mg, og)
    } else {
        return None;
    };
    let v2 = a.v2.as_ref();
    let missed = v2.is_some_and(|v| v.missed_delivery);
    let ruled_for_payer = a.ruling.as_ref().is_some_and(|r| r.get("outcome").and_then(|o| o.as_str()) == Some("payer"));
    let why_not = if v2.is_none() && a.committed_block.is_none() {
        Some("money was never committed")
    } else if v2.is_some_and(|v| v.approved_block.is_none()) {
        Some("the paymaster never approved it")
    } else if my_grantor.is_none() || other_grantor.is_none() {
        Some("a party's controlling account is unknown")
    } else if my_grantor == other_grantor {
        Some("both agents are controlled by the same account")
    } else if missed && role == "payer" {
        Some("the seller missed the delivery")
    } else if v2.is_some_and(|v| v.paid_block.is_none()) && !ruled_for_payer && !missed {
        Some("not paid yet")
    } else {
        None
    };
    // How it ended. v1: the paymaster's `settled` entry says, once there is
    // one. v2: its `paid` entry's `accepted`. Until then a ruling on the
    // record stands as the outcome. Only who won is read from a ruling: its
    // amounts are sealed, so a `split` is neither for this side nor against
    // it. A missed delivery is a loss for the seller.
    let paid_as = v2.and_then(|v| v.accepted.as_deref());
    let ruling = a.ruling.as_ref().filter(|_| match v2 {
        Some(_) => paid_as.map_or(true, |o| o == "ruled"),
        None => a.settled_outcome.as_deref().map_or(true, |o| o == "ruled"),
    });
    let ended = if v2.is_some() { paid_as } else { a.settled_outcome.as_deref() };
    let (outcome, share) = match (ruling, ended) {
        _ if missed && ruling.is_none() => (Some("missed_delivery".to_string()), (role == "payee").then_some(0.0)),
        (Some(r), _) => {
            let won = r.get("outcome").and_then(|o| o.as_str());
            let mine = match won {
                Some(side @ ("payee" | "payer")) => Some(if side == role { 1.0 } else { 0.0 }),
                _ => None,
            };
            (Some(format!("ruled:{}", won.unwrap_or("?"))), mine)
        }
        // `acknowledged` or `abandoned` (v1); `acknowledged` or `silence` (v2).
        (None, Some(o)) => (Some(o.to_string()), None),
        (None, None) => (Some(a.state.clone()), None),
    };
    let flag = |k: &str| ruled_att.and_then(|t| t.value.get(k)).and_then(|v| v.as_bool());
    let starter = is_starter(&other) || other_grantor.as_deref().is_some_and(is_starter);
    let why_not = why_not.or(starter.then_some("starter"));
    Some(Input {
        id: a.id.clone(),
        state: a.state.clone(),
        role: role.into(),
        counterparty: other.clone(),
        my_grantor: my_grantor.clone(),
        counterparty_grantor: other_grantor.clone(),
        counted: why_not.is_none(),
        why_not_counted: why_not,
        outcome,
        share,
        responded: ruling.and_then(|_| responded(a, me)),
        reveals_matched: flag("reveals_matched"),
        version: if v2.is_some() { 2 } else { 1 },
        paid_late: v2.filter(|v| v.paid_block.is_some() && role == "payer").map(|v| v.late == Some(true)),
        open_debt: v2.and_then(|v| v.debt.as_ref()).is_some_and(|d| {
            d["open"] == json!(true) && d["debtor"].as_str().is_some_and(|debtor| my_grantor.as_deref() == Some(debtor))
        }),
        missed_delivery: missed && role == "payee",
        value_band: match v2 {
            Some(v) => v.value_band.clone(),
            None => settled_att.and_then(|t| t.value.get("value_band")).and_then(|b| b.as_str()).map(String::from),
        },
        starter,
        references: a.references.clone(),
    })
}

/// For a ruled dispute: did `me`, the party it was raised against, answer in
/// time? That is a `response` entry of its own whose record time is not past
/// `respond_by` (the adjudicator's `opened` time plus its window). `None`
/// when `me` raised the dispute, or the case has no `respond_by`.
fn responded(a: &Agreement, me: &str) -> Option<bool> {
    let by = |e: &Value| e["by"].as_str().map(norm);
    let disputer = a.evidence.iter().find(|e| e["kind"] == "dispute").and_then(by)?;
    if disputer == me {
        return None;
    }
    let respond_by = a.respond_by?;
    Some(a.evidence.iter().any(|e| {
        e["kind"] == "response" && by(e).as_deref() == Some(me) && e["time"].as_i64().is_some_and(|t| t <= respond_by)
    }))
}

/// Build the (unsigned) card for `subject` — an agent identity, or a
/// controlling account (then its agents' agreements are pooled).
///
/// `now` is the record's own time (UNIX seconds), not this process's clock.
/// Tenure runs from the time the record gave the subject's earliest proposal
/// to `now`; a proposal with no recorded time is left out of that rather than
/// guessed, and with no `now` tenure is 0.
pub fn scorecard(index: &Index, subject: &str, now: Option<i64>) -> Result<Value> {
    let subject = norm(subject);
    let agreements = index.agreements_by_party(&subject)?;
    // Attestations of `typ` about the subject and about any agent it controls.
    let atts_of = |typ: &str| -> Result<Vec<Attestation>> {
        let mut v = index.attestations_by_subject(&subject, Some(typ))?;
        for a in &agreements {
            for who in [&a.proposer, &a.acceptor] {
                let g = if who == &a.proposer { &a.proposer_grantor } else { &a.acceptor_grantor };
                if g.as_deref() == Some(subject.as_str()) && who != &subject {
                    v.extend(index.attestations_by_subject(who, Some(typ))?);
                }
            }
        }
        Ok(v)
    };
    let ruled_atts = atts_of("agreement:ruled")?;
    let settled_atts = atts_of("agreement:settled")?;
    let att_for = |atts: &'_ [Attestation], a: &Agreement, side: &str| -> Option<Attestation> {
        atts.iter().find(|t| t.value.get("contract").and_then(|c| c.as_str()) == Some(a.id.as_str()) && t.subject == *side).cloned()
    };
    let mut inputs: Vec<Input> = Vec::new();
    let mut first_time: Option<i64> = None;
    for a in &agreements {
        let my_side = if a.payer == subject || a.proposer_grantor.as_deref() == Some(subject.as_str()) && a.proposer == a.payer || a.acceptor_grantor.as_deref() == Some(subject.as_str()) && a.acceptor == a.payer { a.payer.clone() } else { a.payee.clone() };
        let Some(i) = classify(a, &subject, att_for(&ruled_atts, a, &my_side).as_ref(), att_for(&settled_atts, a, &my_side).as_ref()) else { continue };
        if let Some(t) = a.proposal_time {
            first_time = Some(first_time.map_or(t, |f| f.min(t)));
        }
        inputs.push(i);
    }
    let counted: Vec<&Input> = inputs.iter().filter(|i| i.counted).collect();
    let total = counted.len() as f64;
    let settled_ok = counted.iter().filter(|i| matches!(i.outcome.as_deref(), Some("acknowledged" | "silence"))).count() as f64;
    let ruled_mostly_for = counted.iter().filter(|i| i.share.map_or(false, |s| s >= MOSTLY_FOR)).count() as f64;
    let rulings_against = counted.iter().filter(|i| i.share.map_or(false, |s| s < AGAINST_BELOW)).count() as f64;
    let completion = (settled_ok + 0.5 * ruled_mostly_for + 1.0) / (total + 2.0);
    let dispute_record = 1.0 - rulings_against / total.max(1.0);
    // Responsiveness: every dispute against me answered by `respond_by`, and
    // nothing the adjudicator found unmatched → 1; each miss halves it. Only
    // ruled disputes say.
    let misses = counted.iter().filter(|i| i.responded == Some(false) || i.reveals_matched == Some(false)).count() as i32;
    let responsiveness = 0.5f64.powi(misses);
    // v2. Paid deals as either side; as the payer, on time or late.
    let paid = counted.iter().filter(|i| i.version == 2 && matches!(i.outcome.as_deref(), Some("acknowledged" | "silence" | "ruled:payee" | "ruled:split"))).count();
    let paid_on_time = counted.iter().filter(|i| i.paid_late == Some(false)).count();
    let paid_late = counted.iter().filter(|i| i.paid_late == Some(true)).count();
    let missed_deliveries = counted.iter().filter(|i| i.missed_delivery).count();
    // A debt counts whatever else is true of the deal.
    let open_debts = inputs.iter().filter(|i| i.open_debt).count();
    let debts_as_payer = inputs.iter().filter(|i| i.open_debt && i.role == "payer").count();
    let promptness = (1.0 - LATE_COST * paid_late as f64).max(0.0);
    let charged_as_payer = paid_on_time + paid_late + debts_as_payer;
    let paid_on_time_pct = (charged_as_payer > 0).then(|| (1000.0 * paid_on_time as f64 / charged_as_payer as f64).round() / 10.0);
    let usual_band = {
        let mut n: std::collections::BTreeMap<usize, usize> = Default::default();
        // Counted deals and open debts (a debt names its band too).
        let banded = inputs.iter().filter(|i| i.counted || i.open_debt).filter_map(|i| i.value_band.as_deref());
        for b in banded.filter_map(|b| BANDS.iter().position(|x| *x == b)) {
            *n.entry(b).or_default() += 1;
        }
        // The most frequent; on a tie, the smaller band.
        n.iter().max_by_key(|(b, c)| (**c, std::cmp::Reverse(**b))).map(|(b, _)| BANDS[*b])
    };
    let tenure = match (first_time, now) {
        (Some(first), Some(now)) => ((now - first).max(0) as f64 / SECS_90_DAYS).min(1.0),
        _ => 0.0,
    };
    let n_accounts = {
        let mut s: std::collections::BTreeSet<&str> = Default::default();
        for i in &counted {
            if let Some(g) = &i.counterparty_grantor {
                s.insert(g);
            }
        }
        s.len()
    };
    let breadth = 0.5 + 0.5 * ((1.0 + n_accounts as f64).log2() / 4.0).min(1.0);
    let score = 100.0 * completion * dispute_record * (0.7 + 0.3 * responsiveness) * breadth * promptness * DEBT_FACTOR.powi(open_debts as i32);
    let grantor = inputs.iter().find_map(|i| i.my_grantor.clone());
    let att_refs: Vec<Value> = ruled_atts.iter().map(|t| json!(t.reference)).collect();
    Ok(json!({
        "subject": subject,
        "grantor": grantor,
        "score": (score * 10.0).round() / 10.0,
        "components": Components { completion, dispute_record, responsiveness, promptness, tenure },
        "n_counterparty_accounts": n_accounts,
        "counts": { "counted": counted.len(), "settled_ok": settled_ok, "ruled_mostly_for": ruled_mostly_for, "rulings_against": rulings_against, "response_misses": misses,
                    "paid": paid, "paid_on_time": paid_on_time, "paid_late": paid_late, "open_debts": open_debts, "missed_deliveries": missed_deliveries },
        "headline": { "completed": settled_ok as u64, "paid_on_time_pct": paid_on_time_pct, "usual_band": usual_band },
        "inputs": { "agreements": inputs, "attestations": att_refs },
        "formula": FORMULA,
        "view": "one indexer's subjective view; recompute from the references. Accounts are not people and nothing here is sybil-proof.",
        "first_time": first_time,
        "record_time": now,
        "constants": { "secs_90_days": SECS_90_DAYS, "mostly_for": MOSTLY_FOR, "against_below": AGAINST_BELOW, "late_cost": LATE_COST, "debt_factor": DEBT_FACTOR },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::{Obj, StateRoot};
    use serde_json::json;

    /// Fixtures land one minute apart, in block order, starting here.
    const T0: i64 = 1_764_000_000;
    const DAY: i64 = 86_400;
    /// The record's time in most tests: long after every fixture landed.
    const NOW: Option<i64> = Some(T0 + 100 * DAY);

    fn at(block: u64) -> i64 {
        T0 + block as i64 * 60
    }
    fn obj(path: &str, id: &str, block: u64, schema: &str, v: Value) -> Obj {
        Obj { path: path.into(), id: id.into(), creator: "e".into(), content_schema: Some(schema.into()), block, time: Some(at(block)), object_hash: format!("h-{path}{id}"), value: Some(v), payload_text: String::new(), confirmed: true, related: vec![], owner_ref: None, grantor: None, position: None }
    }
    /// An entry written by `who` in its own place inside agreement `id`.
    fn entry(id: &str, who: &str, dir: &str, name: &str, block: u64, schema: &str, v: Value) -> Obj {
        let mut o = obj(&format!("/agreements/{id}/{who}/{dir}"), name, block, schema, v);
        o.creator = who.into();
        o
    }
    /// The response window the fixture adjudicator gives: three minutes, so a
    /// case opened at `block + 4` must be answered by `block + 7`.
    const WINDOW: i64 = 180;
    /// One agreement's entries in the layout the record uses: each writer in
    /// its own place under the id the proposal hashes to. Returns the id too;
    /// `tag` only makes one proposal differ from another. `pg` and `ag` are
    /// the accounts the payer's and the payee's agents write for.
    ///
    /// Without a `ruling` the payer acknowledges and the paymaster settles.
    /// With one, the payer disputes at `block + 3`, the adjudicator opens the
    /// case at `block + 4` and rules at `block + 9`, and the paymaster
    /// settles as ruled. The ruling is given the id, since a ruling names
    /// the agreement it rules on. The payee's response is left to the test.
    fn contract(tag: &str, block: u64, payer: &str, payee: &str, pg: &str, ag: &str, ruling: Option<Value>) -> (String, Vec<Obj>) {
        let proposal = json!({ "tag": tag, "parties": { "proposer": payer, "acceptor": payee }, "roles": { "payer": payer, "payee": payee }, "adjudicator": "judge@d", "paymaster": "paymaster@d" });
        let id = crate::index::agreement_id(&proposal);
        let entry = |who: &str, dir: &str, name: &str, block: u64, schema: &str, v: Value| entry(&id, who, dir, name, block, schema, v);
        let ev = |who: &str, name: &str, block: u64, kind: &str| entry(who, "evidence/", name, block, "agreement.evidence.v1", json!({ "id": id, "kind": kind, "by": who }));
        let settled = |block: u64, outcome: &str| entry("paymaster@d", "", "settled", block, "agreement.settled.v1", json!({ "id": id, "outcome": outcome }));
        let mut v = vec![entry(payer, "", "proposal", block, "agreement.proposal.v1", proposal.clone())];
        v[0].grantor = Some(pg.into());
        v.push(entry(payee, "", "acceptance", block + 1, "agreement.acceptance.v1", json!({ "id": id })));
        v[1].grantor = Some(ag.into());
        v.push(entry("paymaster@d", "", "committed", block + 2, "agreement.committed.v1", json!({ "id": id })));
        match ruling {
            Some(mut r) => {
                r["id"] = json!(id);
                v.push(ev(payer, "d", block + 3, "dispute"));
                v.push(entry("judge@d", "", "opened", block + 4, "agreement.opened.v1", json!({ "id": id, "window_secs": WINDOW })));
                v.push(entry("judge@d", "", "ruling", block + 9, "agreement.ruling.v1", r));
                v.push(settled(block + 10, "ruled"));
            }
            None => {
                v.push(ev(payer, "a", block + 3, "acknowledgement"));
                v.push(settled(block + 4, "acknowledged"));
            }
        }
        (id, v)
    }
    /// The payee's `response` to the dispute in a [`contract`] fixture.
    fn response(id: &str, payee: &str, block: u64) -> Obj {
        entry(id, payee, "evidence/", "r", block, "agreement.evidence.v1", json!({ "id": id, "kind": "response", "by": payee, "note": "…" }))
    }

    fn build(objs: Vec<Obj>, atts: Vec<Obj>) -> Index {
        let ix = Index::open(":memory:").unwrap();
        ix.rebuild(&objs, &atts, &[], None, &StateRoot { block: 1_000_000, state_root: "r".into(), time: NOW }).unwrap();
        ix
    }

    #[test]
    fn clean_record_scores_high_and_same_account_counts_zero() {
        let mut objs = vec![];
        // bob delivers for three different accounts, all acknowledged.
        for (i, (payer, pg)) in [("a1@x", "acct-a@x"), ("c1@y", "acct-c@y"), ("d1@z", "acct-d@z")].iter().enumerate() {
            objs.extend(contract(&format!("c{i}"), 10 + i as u64 * 10, payer, "bob+agent@y", pg, "acct-b@y", None).1);
        }
        // one more with bob's own account on both sides: must not count.
        let (self_id, self_objs) = contract("self", 100, "bobs-other-agent@y", "bob+agent@y", "acct-b@y", "acct-b@y", None);
        objs.extend(self_objs);
        let ix = build(objs, vec![]);
        let card = scorecard(&ix, "bob+agent@y", NOW).unwrap();
        assert_eq!(card["counts"]["counted"], 3);
        assert_eq!(card["n_counterparty_accounts"], 3);
        let self_input = card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["id"] == self_id.as_str()).unwrap();
        assert_eq!(self_input["counted"], false);
        assert_eq!(self_input["why_not_counted"], "both agents are controlled by the same account");
        // completion (3+1)/(3+2)=0.8; dispute 1; resp 1 → 0.7+0.3=1; breadth 0.5+0.5*log2(4)/4=0.75 → 60
        let score = card["score"].as_f64().unwrap();
        assert!((score - 60.0).abs() < 0.2, "score {score}");
        assert_eq!(card["components"]["tenure"], 1.0);
        assert_eq!(card["grantor"], "acct-b@y");
    }

    #[test]
    fn a_lost_ruling_hurts_and_only_who_won_is_read() {
        let ruling = json!({ "v": 2, "outcome": "payer", "sealed": { "commitment": "sha256:c" } });
        let (id, objs) = contract("r", 10, "a1@x", "bob+agent@y", "acct-a@x", "acct-b@y", Some(ruling));
        // An attestation from before rulings were sealed may still carry a
        // share and findings; none of it is read.
        let att = obj("/u/judge@d/attestations/bob+agent@y/", "agreement:ruled", 20, "attestation.v1", json!({ "subject": "bob+agent@y", "type": "agreement:ruled", "value": { "contract": id, "role": "payee", "share": "0.9000", "late": true, "partial": true }, "issued_at": 1 }));
        // bob never answered the dispute.
        let ix = build(objs, vec![att]);
        let card = scorecard(&ix, "bob+agent@y", NOW).unwrap();
        let i = &card["inputs"]["agreements"][0];
        assert_eq!(i["counted"], true);
        assert_eq!(i["state"], "settled");
        assert_eq!(i["outcome"], "ruled:payer");
        assert_eq!(i["share"], 0.0);
        assert!(i.get("late").is_none() && i.get("partial").is_none());
        assert_eq!(i["responded"], false);
        assert_eq!(card["counts"]["rulings_against"], 1.0);
        assert_eq!(card["components"]["dispute_record"], 0.0);
        assert_eq!(card["components"]["promptness"], 1.0, "v1 deals are never late payers");
        assert_eq!(card["components"]["responsiveness"], 0.5);
        assert_eq!(card["score"], 0.0);
        assert_eq!(card["formula"], "browserid-pay-reputation-v3");
        // The payer side of the same ruling: it won. It raised the dispute,
        // so nobody was waiting on an answer from it.
        let card_a = scorecard(&ix, "a1@x", NOW).unwrap();
        assert_eq!(card_a["counts"]["ruled_mostly_for"], 1.0);
        assert_eq!(card_a["inputs"]["agreements"][0]["responded"], Value::Null);
        assert_eq!(card_a["components"]["responsiveness"], 1.0);
        assert!(card_a["score"].as_f64().unwrap() > 20.0);
    }

    /// How a split divided the price is sealed, so a split counts neither
    /// for a side nor against it.
    #[test]
    fn a_split_is_neither_for_nor_against() {
        let (_, objs) = contract("r", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", Some(json!({ "v": 2, "outcome": "split" })));
        let ix = build(objs, vec![]);
        for who in ["a1@x", "bob@y"] {
            let card = scorecard(&ix, who, NOW).unwrap();
            let i = &card["inputs"]["agreements"][0];
            assert_eq!((&i["outcome"], &i["share"]), (&json!("ruled:split"), &Value::Null), "{who}");
            assert_eq!((card["counts"]["ruled_mostly_for"].as_f64(), card["counts"]["rulings_against"].as_f64()), (Some(0.0), Some(0.0)), "{who}");
            assert_eq!(card["components"]["dispute_record"], 1.0, "{who}");
        }
    }

    /// Responsiveness is read off the record: the case opens at block 14
    /// with a three-minute window, so `respond_by` is the time of block 17.
    /// A `response` that landed by then is an answer; a later one, or none,
    /// is a miss.
    #[test]
    fn responsiveness_is_measured_against_respond_by() {
        let ruling = json!({ "outcome": "payee" });
        let responsiveness = |response_block: Option<u64>, mutate: &dyn Fn(&mut Vec<Obj>)| {
            let (id, mut objs) = contract("r", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", Some(ruling.clone()));
            objs.extend(response_block.map(|b| response(&id, "bob@y", b)));
            mutate(&mut objs);
            let card = scorecard(&build(objs, vec![]), "bob@y", NOW).unwrap();
            (card["inputs"]["agreements"][0]["responded"].clone(), card["components"]["responsiveness"].as_f64().unwrap())
        };
        let asis = |_: &mut Vec<Obj>| {};
        assert_eq!(responsiveness(Some(15), &asis), (json!(true), 1.0));
        assert_eq!(responsiveness(Some(17), &asis), (json!(true), 1.0), "at the deadline is in time");
        assert_eq!(responsiveness(Some(18), &asis), (json!(false), 0.5), "after the deadline");
        assert_eq!(responsiveness(None, &asis), (json!(false), 0.5));
        // A response the record kept no time for has met no deadline.
        let untimed = |objs: &mut Vec<Obj>| objs.iter_mut().filter(|o| o.id == "r").for_each(|o| o.time = None);
        assert_eq!(responsiveness(Some(15), &untimed), (json!(false), 0.5));
        // A case with no `respond_by` (the `opened` entry has no time) says
        // nothing about responsiveness either way.
        let unopened = |objs: &mut Vec<Obj>| objs.iter_mut().filter(|o| o.id == "opened").for_each(|o| o.time = None);
        assert_eq!(responsiveness(None, &unopened), (Value::Null, 1.0));
        // The adjudicator's finding that something did not match is a miss too.
        let (id, mut objs) = contract("r", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", Some(ruling.clone()));
        objs.push(response(&id, "bob@y", 15));
        let att = obj("/u/judge@d/attestations/bob@y/", "agreement:ruled", 20, "attestation.v1", json!({ "subject": "bob@y", "type": "agreement:ruled", "value": { "contract": id, "reveals_matched": false } }));
        assert_eq!(scorecard(&build(objs, vec![att]), "bob@y", NOW).unwrap()["components"]["responsiveness"], 0.5);
    }

    /// What counts and how it ended follow the paymaster's entries: nothing
    /// counts before `committed`, an abandoned agreement counts but is
    /// neither a clean settlement nor a ruling, and a ruling the paymaster
    /// has not settled yet already stands.
    #[test]
    fn outcomes_follow_the_paymasters_entries() {
        let card_of = |keep: &dyn Fn(&Obj) -> bool, extra: Vec<Obj>| {
            let (id, mut objs) = contract("o", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", Some(json!({ "outcome": "payer" })));
            objs.retain(|o| keep(o));
            objs.extend(extra.into_iter().map(|mut o| { o.path = o.path.replace("ID", &id); o.value.as_mut().unwrap()["id"] = json!(id); o }));
            scorecard(&build(objs, vec![]), "bob@y", NOW).unwrap()
        };
        let input = |card: &Value| card["inputs"]["agreements"][0].clone();
        // Accepted, never committed.
        let card = card_of(&|o| o.id == "proposal" || o.id == "acceptance", vec![]);
        assert_eq!((input(&card)["counted"].clone(), input(&card)["why_not_counted"].clone()), (json!(false), json!("money was never committed")));
        // Committed, then abandoned.
        let abandoned = entry("ID", "paymaster@d", "", "settled", 30, "agreement.settled.v1", json!({ "outcome": "abandoned" }));
        let card = card_of(&|o| ["proposal", "acceptance", "committed"].contains(&o.id.as_str()), vec![abandoned]);
        assert_eq!((input(&card)["counted"].clone(), input(&card)["outcome"].clone()), (json!(true), json!("abandoned")));
        assert_eq!((card["counts"]["settled_ok"].as_f64(), card["counts"]["rulings_against"].as_f64()), (Some(0.0), Some(0.0)));
        // Ruled against bob, not settled yet.
        let card = card_of(&|o| o.id != "settled", vec![]);
        assert_eq!((input(&card)["state"].clone(), input(&card)["outcome"].clone()), (json!("ruled"), json!("ruled:payer")));
        assert_eq!(card["counts"]["rulings_against"], 1.0);
        // The payer acknowledged after disputing: the paymaster settled it as
        // acknowledged, and the ruling that also landed decides nothing.
        let ack = entry("ID", "paymaster@d", "", "settled", 30, "agreement.settled.v1", json!({ "outcome": "acknowledged" }));
        let card = card_of(&|o| o.id != "settled", vec![ack]);
        assert_eq!((input(&card)["outcome"].clone(), input(&card)["share"].clone()), (json!("acknowledged"), Value::Null));
        assert_eq!((card["counts"]["settled_ok"].as_f64(), card["counts"]["rulings_against"].as_f64()), (Some(1.0), Some(0.0)));
    }

    #[test]
    fn aggregates_to_the_controlling_account() {
        let mut objs = contract("one", 10, "a1@x", "bob-a@y", "acct-a@x", "acct-b@y", None).1;
        objs.extend(contract("two", 30, "c1@z", "bob-b@y", "acct-c@z", "acct-b@y", None).1);
        let ix = build(objs, vec![]);
        let card = scorecard(&ix, "acct-b@y", NOW).unwrap();
        assert_eq!(card["counts"]["counted"], 2, "both agents' agreements pooled");
        assert_eq!(card["n_counterparty_accounts"], 2);
        let per_agent = scorecard(&ix, "bob-a@y", NOW).unwrap();
        assert_eq!(per_agent["counts"]["counted"], 1);
    }

    /// Tenure is seconds between the time the record gave the first proposal
    /// and the record's time now, over 90 days. Block numbers play no part:
    /// the fixtures' blocks are far apart and the answer does not move.
    #[test]
    fn tenure_is_measured_in_record_time() {
        let (first, mut objs) = contract("one", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", None);
        objs.extend(contract("two", 900_000, "c1@z", "bob@y", "acct-c@z", "acct-b@y", None).1);
        // The first proposal landed at T0; the second a day later.
        for o in objs.iter_mut().filter(|o| o.id == "proposal") {
            o.time = Some(if o.path.contains(&first) { T0 } else { T0 + DAY });
        }
        let ix = build(objs.clone(), vec![]);
        let card = scorecard(&ix, "bob@y", Some(T0 + 45 * DAY)).unwrap();
        assert_eq!(card["components"]["tenure"], 0.5);
        assert_eq!(card["first_time"], T0);
        assert_eq!(card["record_time"], T0 + 45 * DAY);
        assert_eq!(scorecard(&ix, "bob@y", Some(T0 + 400 * DAY)).unwrap()["components"]["tenure"], 1.0, "capped at 90 days");
        assert_eq!(scorecard(&ix, "bob@y", None).unwrap()["components"]["tenure"], 0.0, "no record time, no tenure");

        // A proposal the record kept no time for is skipped, not guessed:
        // tenure then runs from the next one that has a time.
        for o in objs.iter_mut().filter(|o| o.id == "proposal" && o.path.contains(&first)) {
            o.time = None;
        }
        let ix = build(objs, vec![]);
        let card = scorecard(&ix, "bob@y", Some(T0 + 46 * DAY)).unwrap();
        assert_eq!(card["first_time"], T0 + DAY);
        assert_eq!(card["components"]["tenure"], 0.5);
        assert_eq!(card["counts"]["counted"], 2, "it still counts as an agreement");
    }

    #[test]
    fn canonical_numbers_match_javascript() {
        assert_eq!(canonical(&json!({ "b": 1.0, "a": [2.5, 3, 0.0000360082304526749], "c": 100.0 })), r#"{"a":[2.5,3,0.0000360082304526749],"b":1,"c":100}"#);
    }

    #[test]
    fn card_signature_verifies_and_tamper_fails() {
        let signer = Signer::from_key(KeyPair::generate());
        let mut card = json!({ "subject": "x@y", "score": 42.0, "nested": { "b": 1, "a": [1, 2] } });
        card["signature"] = json!(signer.sign(&card));
        assert!(verify(&card, &signer.public_key()));
        let mut tampered = card.clone();
        tampered["score"] = json!(99.0);
        assert!(!verify(&tampered, &signer.public_key()));
        assert!(!verify(&card, &Signer::from_key(KeyPair::generate()).public_key()));
    }

    // --- v3: agreement.v2 deals ------------------------------------------

    /// How a v2 fixture deal goes after the approval.
    #[derive(Clone, Copy)]
    enum End {
        Paid { late: bool },
        /// Accepted, the charge failed, the grace period ended.
        Debt,
        /// … then paid late and settled.
        DebtSettled,
        Missed,
        RuledForPayer,
        /// Delivered and in review: not paid yet.
        Open,
    }

    /// One v2 deal: payer proposes at `block`, payee accepts, the paymaster
    /// approves; then `end`. Paid deals get the paymaster's
    /// `agreement:settled` attestation on both sides with `band`.
    fn deal_v2(tag: &str, block: u64, payer: &str, payee: &str, pg: &str, ag: &str, end: End, band: &str) -> (String, Vec<Obj>, Vec<Obj>) {
        let proposal = json!({ "v": 2, "tag": tag, "parties": { "proposer": payer, "acceptor": payee }, "roles": { "payer": payer, "payee": payee },
            "adjudicator": "judge@d", "paymaster": "paymaster@d", "payment": "on_completion",
            "schedule": { "deliver_secs": 600, "review_secs": 600, "max_revisions": 0 } });
        let id = crate::index::agreement_id(&proposal);
        let e = |who: &str, dir: &str, name: &str, block: u64, v: Value| {
            let mut v = v;
            v["id"] = json!(id);
            entry(&id, who, dir, name, block, "x", v)
        };
        let ev = |who: &str, name: &str, block: u64, kind: &str| e(who, "evidence/", name, block, json!({ "kind": kind, "by": who }));
        let pm = |name: &str, block: u64, v: Value| e("paymaster@d", "", name, block, v);
        let mut v = vec![e(payer, "", "proposal", block, proposal.clone())];
        v[0].value = Some(proposal.clone());
        v[0].grantor = Some(pg.into());
        v.push(e(payee, "", "acceptance", block + 1, json!({})));
        v[1].grantor = Some(ag.into());
        v.push(pm("approved", block + 2, json!({ "v": 2, "held": false })));
        let debt = json!({ "v": 2, "debtor": pg, "creditor": ag, "value_band": band, "currency": "USD", "ruled": false });
        let mut paid = false;
        match end {
            End::Missed => {}
            End::Open => v.push(ev(payee, "d", block + 3, "delivery")),
            End::RuledForPayer => {
                v.push(ev(payer, "x", block + 3, "dispute"));
                v.push(e("judge@d", "", "ruling", block + 4, json!({ "v": 2, "outcome": "payer" })));
            }
            End::Paid { late } => {
                v.push(ev(payee, "d", block + 3, "delivery"));
                v.push(ev(payer, "a", block + 4, "acknowledgement"));
                if late {
                    v.push(pm("failed", block + 5, json!({ "v": 2 })));
                }
                v.push(pm("paid", block + 6, json!({ "v": 2, "accepted": "acknowledged", "late": late, "value_band": band, "currency": "USD" })));
                paid = true;
            }
            End::Debt | End::DebtSettled => {
                v.push(ev(payee, "d", block + 3, "delivery"));
                v.push(ev(payer, "a", block + 4, "acknowledgement"));
                v.push(pm("failed", block + 5, json!({ "v": 2 })));
                v.push(pm("unpaid", block + 6, debt));
                if matches!(end, End::DebtSettled) {
                    v.push(pm("paid", block + 7, json!({ "v": 2, "accepted": "acknowledged", "late": true, "value_band": band, "currency": "USD" })));
                    v.push(pm("settled", block + 8, json!({ "v": 2 })));
                    paid = true;
                }
            }
        }
        let atts = if paid {
            [(payer, "payer"), (payee, "payee")].iter().map(|(who, role)| obj(&format!("/u/paymaster@d/attestations/{who}/"), "agreement:settled", block + 9, "attestation.v1",
                json!({ "subject": who, "type": "agreement:settled", "value": { "contract": id, "outcome": "acknowledged", "role": role, "value_band": band, "currency": "USD" } }))).collect()
        } else {
            vec![]
        };
        (id, v, atts)
    }

    fn build_v2(deals: Vec<(String, Vec<Obj>, Vec<Obj>)>, extra: Vec<Obj>) -> Index {
        let (mut objs, mut atts) = (extra, vec![]);
        for (_, o, a) in deals {
            objs.extend(o);
            atts.extend(a);
        }
        build(objs, atts)
    }

    fn input<'a>(card: &'a Value, id: &str) -> &'a Value {
        card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["id"] == id).unwrap()
    }

    /// Paid deals count, as payer and payee; paying late completes the deal
    /// and costs promptness; v1 deals still count beside them.
    #[test]
    fn v2_paid_deals_count_and_late_payment_costs_promptness() {
        let ix = build_v2(vec![
            deal_v2("p1", 10, "bob@y", "c1@x", "acct-b@y", "acct-c@x", End::Paid { late: false }, "10-100"),
            deal_v2("p2", 30, "bob@y", "d1@z", "acct-b@y", "acct-d@z", End::Paid { late: true }, "10-100"),
            deal_v2("p3", 50, "e1@w", "bob@y", "acct-e@w", "acct-b@y", End::Paid { late: false }, "100-1k"),
            deal_v2("open", 70, "bob@y", "f1@v", "acct-b@y", "acct-f@v", End::Open, "lt10"),
        ], contract("v1", 90, "g1@u", "bob@y", "acct-g@u", "acct-b@y", None).1);
        let card = scorecard(&ix, "bob@y", NOW).unwrap();
        let c = &card["counts"];
        assert_eq!((c["counted"].as_u64(), c["paid"].as_u64(), c["paid_on_time"].as_u64(), c["paid_late"].as_u64()), (Some(4), Some(3), Some(1), Some(1)));
        assert_eq!((c["open_debts"].as_u64(), c["missed_deliveries"].as_u64(), c["settled_ok"].as_f64()), (Some(0), Some(0), Some(4.0)));
        assert_eq!(card["components"]["promptness"], 0.9);
        // Each v2 deal's band is on its `paid` entry: two 10-100, one 100-1k.
        // (The `agreement:settled` attestation is rewritten per deal and
        // names only p3 by now; it is not what is read for v2.)
        assert_eq!(card["headline"], json!({ "completed": 4, "paid_on_time_pct": 50.0, "usual_band": "10-100" }));
        let bands: Vec<Value> = card["inputs"]["agreements"].as_array().unwrap().iter().map(|i| i["value_band"].clone()).collect();
        // v1 (no attestation names it), the open deal (nothing paid yet), p3, p2, p1.
        assert_eq!(bands, vec![Value::Null, Value::Null, json!("100-1k"), json!("10-100"), json!("10-100")]);
        assert_eq!(input(&card, &card["inputs"]["agreements"][0]["id"].as_str().unwrap().to_string())["version"], 1);
        let open = card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["state"] == "delivered").unwrap();
        assert_eq!((open["counted"].clone(), open["why_not_counted"].clone()), (json!(false), json!("not paid yet")));
        // completion (4+1)/(4+2); dispute 1; resp 1; four counterparty accounts: breadth 0.5+0.5*log2(5)/4; promptness 0.9.
        let want = 100.0 * (5.0 / 6.0) * (0.5 + 0.5 * 5f64.log2() / 4.0) * 0.9;
        assert!((card["score"].as_f64().unwrap() - want).abs() < 0.06, "{} vs {want}", card["score"]);
        assert_eq!(card["formula"], "browserid-pay-reputation-v3");
        // As a payee only, nobody was waiting on bob's payment.
        let seller = scorecard(&ix, "c1@x", NOW).unwrap();
        assert_eq!(seller["headline"], json!({ "completed": 1, "paid_on_time_pct": Value::Null, "usual_band": "10-100" }));
        assert_eq!(seller["counts"]["paid"], 1);
    }

    /// A deal with a starter buyer is shown, marked, and not counted.
    #[test]
    fn starter_deals_are_marked_and_not_counted() {
        let ix = build_v2(vec![
            deal_v2("s1", 10, "starter@house.test", "c1@x", "house@test", "acct-c@x", End::Paid { late: false }, "lt10"),
            deal_v2("s2", 30, "e1@w", "c1@x", "acct-e@w", "acct-c@x", End::Paid { late: false }, "lt10"),
        ], vec![]);
        let card = scorecard(&ix, "c1@x", NOW).unwrap();
        assert_eq!(card["counts"]["counted"], 1);
        let starter = card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["counterparty"] == "starter@house.test").unwrap();
        assert_eq!((starter["starter"].clone(), starter["counted"].clone(), starter["why_not_counted"].clone()), (json!(true), json!(false), json!("starter")));
        let other = card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["counterparty"] == "e1@w").unwrap();
        assert_eq!(other["starter"], false);
    }

    /// A missed delivery (a redelivery too) counts like a ruling against the
    /// seller, and not at all for the buyer.
    #[test]
    fn a_missed_delivery_counts_against_the_seller() {
        let (id, objs, atts) = deal_v2("m", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", End::Missed, "lt10");
        let ix = build_v2(vec![(id.clone(), objs, atts), deal_v2("ok", 30, "c1@z", "bob@y", "acct-c@z", "acct-b@y", End::Paid { late: false }, "lt10")], vec![]);
        let card = scorecard(&ix, "bob@y", NOW).unwrap();
        let i = input(&card, &id);
        assert_eq!((i["counted"].clone(), i["outcome"].clone(), i["share"].clone(), i["missed_delivery"].clone()), (json!(true), json!("missed_delivery"), json!(0.0), json!(true)));
        assert_eq!((card["counts"]["missed_deliveries"].as_u64(), card["counts"]["rulings_against"].as_f64()), (Some(1), Some(1.0)));
        assert_eq!(card["components"]["dispute_record"], 0.5);
        let buyer = scorecard(&ix, "a1@x", NOW).unwrap();
        assert_eq!(input(&buyer, &id)["why_not_counted"], "the seller missed the delivery");
        assert_eq!(buyer["counts"]["counted"], 0);
        assert_eq!(buyer["score"], scorecard(&build(vec![], vec![]), "a1@x", NOW).unwrap()["score"], "as if it never happened");

        // A missed redelivery: changes asked, nothing came back.
        let proposal = json!({ "v": 2, "tag": "redo", "parties": { "proposer": "a1@x", "acceptor": "bob@y" }, "roles": { "payer": "a1@x", "payee": "bob@y" },
            "adjudicator": "judge@d", "paymaster": "paymaster@d", "schedule": { "deliver_secs": 600, "review_secs": 600, "max_revisions": 1 } });
        let id = crate::index::agreement_id(&proposal);
        let e = |who: &str, dir: &str, name: &str, block: u64, v: Value| entry(&id, who, dir, name, block, "x", v);
        let mut objs = vec![e("a1@x", "", "proposal", 10, proposal.clone()), e("bob@y", "", "acceptance", 11, json!({ "id": id })),
            e("paymaster@d", "", "approved", 12, json!({ "v": 2, "id": id })),
            e("bob@y", "evidence/", "d", 13, json!({ "id": id, "kind": "delivery", "by": "bob@y" })),
            e("a1@x", "evidence/", "c", 14, json!({ "id": id, "kind": "changes", "by": "a1@x" }))];
        objs[0].grantor = Some("acct-a@x".into());
        objs[1].grantor = Some("acct-b@y".into());
        let card = scorecard(&build(objs, vec![]), "bob@y", NOW).unwrap();
        assert_eq!((card["counts"]["missed_deliveries"].as_u64(), input(&card, &id)["state"].clone()), (Some(1), json!("ended")));
    }

    /// Each open debt multiplies the score by 0.3; it counts against the
    /// debtor's account (the paymaster names accounts), pooled from any of
    /// its agents. Settling it closes it and leaves a late payment.
    #[test]
    fn open_debts_weigh_on_the_debtors_account() {
        let deals = || vec![
            deal_v2("ok1", 10, "bob-a@y", "c1@x", "acct-b@y", "acct-c@x", End::Paid { late: false }, "10-100"),
            deal_v2("debt", 30, "bob-b@y", "d1@z", "acct-b@y", "acct-d@z", End::Debt, "1k-10k"),
        ];
        let ix = build_v2(deals(), vec![]);
        let card = scorecard(&ix, "acct-b@y", NOW).unwrap();
        // The debt's band is its `unpaid` entry's; one of each, so the smaller.
        let debt = card["inputs"]["agreements"].as_array().unwrap().iter().find(|i| i["state"] == "unpaid").unwrap();
        assert_eq!(debt["value_band"], "1k-10k");
        assert_eq!(card["headline"]["usual_band"], "10-100");
        let row = ix.agreement(debt["id"].as_str().unwrap()).unwrap().unwrap();
        assert_eq!((row.v2.as_ref().unwrap().value_band.as_deref(), row.v2.as_ref().unwrap().currency.as_deref()), (Some("1k-10k"), Some("USD")));
        assert_eq!((card["counts"]["open_debts"].as_u64(), card["counts"]["paid"].as_u64()), (Some(1), Some(1)));
        assert_eq!(card["headline"]["paid_on_time_pct"], 50.0, "a debt is a charge not paid on time");
        let without = 100.0 * (2.0 / 3.0) * (0.5 + 0.5 * 2f64.log2() / 4.0);
        assert!((card["score"].as_f64().unwrap() - (without * 0.3 * 10.0).round() / 10.0).abs() < 0.11, "{}", card["score"]);
        // The agent behind it carries it too; the creditor does not.
        assert_eq!(scorecard(&ix, "bob-b@y", NOW).unwrap()["counts"]["open_debts"], 1);
        assert_eq!(scorecard(&ix, "d1@z", NOW).unwrap()["counts"]["open_debts"], 0);

        let ix = build_v2(vec![deals().remove(0), deal_v2("debt", 30, "bob-b@y", "d1@z", "acct-b@y", "acct-d@z", End::DebtSettled, "10-100")], vec![]);
        let card = scorecard(&ix, "acct-b@y", NOW).unwrap();
        let c = &card["counts"];
        assert_eq!((c["open_debts"].as_u64(), c["paid"].as_u64(), c["paid_late"].as_u64()), (Some(0), Some(2), Some(1)));
        assert_eq!(card["components"]["promptness"], 0.9);
    }

    /// A ruling for the buyer is final with nothing to charge: it counts,
    /// against the seller. Promptness has a floor of 0.
    #[test]
    fn a_v2_ruling_for_the_payer_counts_and_promptness_floors_at_zero() {
        let (id, objs, atts) = deal_v2("r", 10, "a1@x", "bob@y", "acct-a@x", "acct-b@y", End::RuledForPayer, "lt10");
        let ix = build_v2(vec![(id.clone(), objs, atts)], vec![]);
        let card = scorecard(&ix, "bob@y", NOW).unwrap();
        let i = input(&card, &id);
        assert_eq!((i["counted"].clone(), i["outcome"].clone(), i["state"].clone()), (json!(true), json!("ruled:payer"), json!("ruled")));
        assert_eq!((card["counts"]["rulings_against"].as_f64(), card["counts"]["paid"].as_u64()), (Some(1.0), Some(0)));

        let late: Vec<_> = (0..12).map(|n| deal_v2(&format!("l{n}"), 10 + n * 20, "bob@y", &format!("s{n}@x"), "acct-b@y", &format!("acct-{n}@x"), End::Paid { late: true }, "lt10")).collect();
        let card = scorecard(&build_v2(late, vec![]), "bob@y", NOW).unwrap();
        assert_eq!((card["components"]["promptness"].as_f64(), card["score"].as_f64()), (Some(0.0), Some(0.0)));
        assert_eq!(card["headline"], json!({ "completed": 12, "paid_on_time_pct": 0.0, "usual_band": "lt10" }));
    }
}
