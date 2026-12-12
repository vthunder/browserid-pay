//! The scorecard — `browserid-pay-reputation-v2`, one indexer's view
//! (docs/plans/2026-09-16-reputation-design-draft.md, "The scorecard").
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

pub const FORMULA: &str = "browserid-pay-reputation-v2";
/// Tenure is the time since the subject's first proposal landed in the
/// record, as a share of 90 days (in seconds).
pub const SECS_90_DAYS: f64 = 7_776_000.0;
/// A ruling that awarded this side at least this share counts as "mostly for".
const MOSTLY_FOR: f64 = 0.8;
/// … and below this share counts as a ruling against.
const AGAINST_BELOW: f64 = 0.5;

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
    pub references: Vec<crate::index::Reference>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Components {
    pub completion: f64,
    pub dispute_record: f64,
    pub responsiveness: f64,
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
fn classify(a: &Agreement, subject: &str, ruled_att: Option<&Attestation>) -> Option<Input> {
    let (role, me, other, my_grantor, other_grantor) = if a.payer == subject || a.proposer_grantor.as_deref() == Some(subject) && a.proposer == a.payer || a.acceptor_grantor.as_deref() == Some(subject) && a.acceptor == a.payer {
        let (mg, og) = if a.proposer == a.payer { (&a.proposer_grantor, &a.acceptor_grantor) } else { (&a.acceptor_grantor, &a.proposer_grantor) };
        ("payer", &a.payer, &a.payee, mg, og)
    } else if a.payee == subject || a.proposer_grantor.as_deref() == Some(subject) && a.proposer == a.payee || a.acceptor_grantor.as_deref() == Some(subject) && a.acceptor == a.payee {
        let (mg, og) = if a.proposer == a.payee { (&a.proposer_grantor, &a.acceptor_grantor) } else { (&a.acceptor_grantor, &a.proposer_grantor) };
        ("payee", &a.payee, &a.payer, mg, og)
    } else {
        return None;
    };
    let why_not = if a.committed_block.is_none() {
        Some("money was never committed")
    } else if my_grantor.is_none() || other_grantor.is_none() {
        Some("a party's controlling account is unknown")
    } else if my_grantor == other_grantor {
        Some("both agents are controlled by the same account")
    } else {
        None
    };
    // How it ended. The paymaster's `settled` entry says, once there is one;
    // until then a ruling on the record stands as the outcome. Only who won
    // is read from a ruling: its amounts are sealed, so a `split` is neither
    // for this side nor against it.
    let ruling = a.ruling.as_ref().filter(|_| a.settled_outcome.as_deref().map_or(true, |o| o == "ruled"));
    let (outcome, share) = match (ruling, a.settled_outcome.as_deref()) {
        (Some(r), _) => {
            let won = r.get("outcome").and_then(|o| o.as_str());
            let mine = match won {
                Some(side @ ("payee" | "payer")) => Some(if side == role { 1.0 } else { 0.0 }),
                _ => None,
            };
            (Some(format!("ruled:{}", won.unwrap_or("?"))), mine)
        }
        // `acknowledged` or `abandoned`.
        (None, Some(o)) => (Some(o.to_string()), None),
        (None, None) => (Some(a.state.clone()), None),
    };
    let flag = |k: &str| ruled_att.and_then(|t| t.value.get(k)).and_then(|v| v.as_bool());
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
    let ruled_atts: Vec<Attestation> = {
        // Attestations about the subject and about any agent it controls.
        let mut v = index.attestations_by_subject(&subject, Some("agreement:ruled"))?;
        for a in &agreements {
            for who in [&a.proposer, &a.acceptor] {
                let g = if who == &a.proposer { &a.proposer_grantor } else { &a.acceptor_grantor };
                if g.as_deref() == Some(subject.as_str()) && who != &subject {
                    v.extend(index.attestations_by_subject(who, Some("agreement:ruled"))?);
                }
            }
        }
        v
    };
    let ruled_for = |a: &Agreement, side: &str| -> Option<&Attestation> {
        ruled_atts.iter().find(|t| t.value.get("contract").and_then(|c| c.as_str()) == Some(a.id.as_str()) && t.subject == *side)
    };
    let mut inputs: Vec<Input> = Vec::new();
    let mut first_time: Option<i64> = None;
    for a in &agreements {
        let my_side = if a.payer == subject || a.proposer_grantor.as_deref() == Some(subject.as_str()) && a.proposer == a.payer || a.acceptor_grantor.as_deref() == Some(subject.as_str()) && a.acceptor == a.payer { a.payer.clone() } else { a.payee.clone() };
        let Some(i) = classify(a, &subject, ruled_for(a, &my_side)) else { continue };
        if let Some(t) = a.proposal_time {
            first_time = Some(first_time.map_or(t, |f| f.min(t)));
        }
        inputs.push(i);
    }
    let counted: Vec<&Input> = inputs.iter().filter(|i| i.counted).collect();
    let total = counted.len() as f64;
    let settled_ok = counted.iter().filter(|i| i.outcome.as_deref() == Some("acknowledged")).count() as f64;
    let ruled_mostly_for = counted.iter().filter(|i| i.share.map_or(false, |s| s >= MOSTLY_FOR)).count() as f64;
    let rulings_against = counted.iter().filter(|i| i.share.map_or(false, |s| s < AGAINST_BELOW)).count() as f64;
    let completion = (settled_ok + 0.5 * ruled_mostly_for + 1.0) / (total + 2.0);
    let dispute_record = 1.0 - rulings_against / total.max(1.0);
    // Responsiveness: every dispute against me answered by `respond_by`, and
    // nothing the adjudicator found unmatched → 1; each miss halves it. Only
    // ruled disputes say.
    let misses = counted.iter().filter(|i| i.responded == Some(false) || i.reveals_matched == Some(false)).count() as i32;
    let responsiveness = 0.5f64.powi(misses);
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
    let score = 100.0 * completion * dispute_record * (0.7 + 0.3 * responsiveness) * breadth;
    let grantor = inputs.iter().find_map(|i| i.my_grantor.clone());
    let att_refs: Vec<Value> = ruled_atts.iter().map(|t| json!(t.reference)).collect();
    Ok(json!({
        "subject": subject,
        "grantor": grantor,
        "score": (score * 10.0).round() / 10.0,
        "components": Components { completion, dispute_record, responsiveness, tenure },
        "n_counterparty_accounts": n_accounts,
        "counts": { "counted": counted.len(), "settled_ok": settled_ok, "ruled_mostly_for": ruled_mostly_for, "rulings_against": rulings_against, "response_misses": misses },
        "inputs": { "agreements": inputs, "attestations": att_refs },
        "formula": FORMULA,
        "view": "one indexer's subjective view; recompute from the references. Accounts are not people and nothing here is sybil-proof.",
        "first_time": first_time,
        "record_time": now,
        "constants": { "secs_90_days": SECS_90_DAYS, "mostly_for": MOSTLY_FOR, "against_below": AGAINST_BELOW },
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
        Obj { path: path.into(), id: id.into(), creator: "e".into(), content_schema: Some(schema.into()), block, time: Some(at(block)), object_hash: format!("h-{path}{id}"), value: Some(v), payload_text: String::new(), confirmed: true, related: vec![], owner_ref: None, grantor: None }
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
        assert!(card["components"].get("promptness").is_none());
        assert_eq!(card["components"]["responsiveness"], 0.5);
        assert_eq!(card["score"], 0.0);
        assert_eq!(card["formula"], "browserid-pay-reputation-v2");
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
}
