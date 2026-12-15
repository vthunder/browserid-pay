//! Ruling: Claude reads the terms, obligations and evidence and returns a
//! strict JSON ruling; we validate it before anything is signed.

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use browserid_core::device::parse_money_minor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A validated ruling: with a salt added, the plaintext that is sealed to
/// the parties and the paymaster. Only `outcome` goes on the record in the
/// clear.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ruling {
    pub v: u8,
    pub id: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<Split>,
    pub fee: String,
    pub reasoning: String,
    /// Which party was late against the terms' deadlines: `payee` | `payer` | `none`.
    #[serde(default = "none")]
    pub late_party: String,
    /// The performance was partial (some but not all of what the terms required).
    #[serde(default)]
    pub partial: bool,
}

fn none() -> String {
    "none".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Split {
    pub payee: String,
    pub payer: String,
}

/// Everything the ruler sees.
pub struct CaseFile {
    pub contract_id: String,
    pub terms: Value,
    pub proposal: Value,
    pub evidence: Vec<Value>,
    pub dispute_note: Option<String>,
    pub disputed_by: String,
    /// The other party's `response` entry, if it wrote one: `{ by, note, time }`.
    pub response: Option<Value>,
    /// Every commitment somebody opened: `{ evidence_id, by, commitment,
    /// matched: true, content }`. The content was checked to hash to the
    /// commitment on that evidence entry before it was kept, so only matching
    /// content is ever here.
    pub opened: Vec<Value>,
    /// Whether the response window passed with no response.
    pub window_expired: bool,
    /// v2: the record's time of the paymaster's `approved`, where the deal's
    /// clock starts.
    pub approved_at: Option<i64>,
}

impl CaseFile {
    /// A `v: 2` agreement: paid at completion, timed by its schedule.
    pub fn v2(&self) -> bool {
        self.proposal["v"].as_u64() == Some(2)
    }

    /// The system prompt for this case's version.
    pub fn instructions(&self) -> String {
        if self.v2() {
            format!("{SYSTEM_V2}\n\nHow to read the evidence: {READING}\n\n{READING_V2}")
        } else {
            format!("{SYSTEM}\n\nHow to read the evidence: {READING}")
        }
    }

    /// The case as the model is given it.
    pub fn for_model(&self) -> Value {
        let mut v = self.for_model_v1();
        if self.v2() {
            v["approved_at"] = json!(self.approved_at);
        }
        v
    }

    fn for_model_v1(&self) -> Value {
        json!({
            "contract_id": self.contract_id,
            "terms": self.terms,
            "proposal": self.proposal,
            "evidence": self.evidence,
            "dispute": { "by": self.disputed_by, "note": self.dispute_note },
            "response": self.response,
            "opened": self.opened,
            "response_window_expired_without_response": self.window_expired,
        })
    }
}

#[async_trait]
pub trait Ruler: Send + Sync {
    /// Return the model's raw JSON ruling (validated by [`validate`]).
    async fn rule(&self, case: &CaseFile) -> Result<Value>;
}

/// Validate a model-produced ruling against the terms: outcome vocabulary,
/// split sums to the price, fee vocabulary, reasoning present.
pub fn validate(raw: &Value, contract_id: &str, terms: &Value) -> Result<Ruling> {
    let outcome = raw["outcome"].as_str().context("ruling: no outcome")?.to_string();
    if !matches!(outcome.as_str(), "payee" | "payer" | "split") {
        bail!("ruling: outcome must be payee | payer | split, got {outcome}");
    }
    let fee = raw["fee"].as_str().unwrap_or("escrow").to_string();
    if !matches!(fee.as_str(), "escrow" | "payer" | "payee") {
        bail!("ruling: fee must be escrow | payer | payee");
    }
    let reasoning = raw["reasoning"].as_str().unwrap_or("").trim().to_string();
    if reasoning.is_empty() {
        bail!("ruling: reasoning is required");
    }
    let late_party = raw["late_party"].as_str().unwrap_or("none").to_string();
    if !matches!(late_party.as_str(), "payee" | "payer" | "none") {
        bail!("ruling: late_party must be payee | payer | none");
    }
    let partial = match &raw["partial"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => bail!("ruling: partial must be a boolean"),
    };
    let mut outcome = outcome;
    let split = if outcome == "split" {
        let s = &raw["split"];
        let payee = s["payee"].as_str().context("ruling: split.payee")?.to_string();
        let payer = s["payer"].as_str().context("ruling: split.payer")?.to_string();
        let price = terms["price"]["amount"].as_str().context("terms: price.amount")?;
        let (a, b, p) = (
            parse_money_minor(&payee).context("split.payee amount")?,
            parse_money_minor(&payer).context("split.payer amount")?,
            parse_money_minor(price).context("price amount")?,
        );
        if a + b != p {
            bail!("ruling: split {payee} + {payer} != price {price}");
        }
        // The outcome is all the record says in public, so it has to be
        // true: a "split" that gives one side everything is that side's win.
        if b == 0 {
            outcome = "payee".into();
            None
        } else if a == 0 {
            outcome = "payer".into();
            None
        } else {
            Some(Split { payee, payer })
        }
    } else {
        None
    };
    // v2: the fee is the side ruled against; on a split, the side that gets
    // less (the payer on an even split). Not the model's to choose.
    let fee = if terms["v"].as_u64() == Some(2) {
        match (outcome.as_str(), &split) {
            ("payee", _) => "payer".to_string(),
            ("payer", _) => "payee".to_string(),
            (_, Some(s)) => {
                let (a, b) = (parse_money_minor(&s.payee).unwrap_or(0), parse_money_minor(&s.payer).unwrap_or(0));
                if a < b { "payee" } else { "payer" }.to_string()
            }
            _ => fee,
        }
    } else {
        fee
    };
    Ok(Ruling { v: chain::ruling::VERSION as u8, id: contract_id.to_string(), outcome, split, fee, reasoning: reasoning.chars().take(4000).collect(), late_party, partial })
}

/// Dev/demo ruler: returns a fixed JSON ruling (`JUDGE_FAKE_RULING`), so the
/// whole dispute path runs without a model. Never set in production.
pub struct StaticRuler(pub Value);

#[async_trait]
impl Ruler for StaticRuler {
    async fn rule(&self, _case: &CaseFile) -> Result<Value> {
        Ok(self.0.clone())
    }
}

pub struct ClaudeRuler {
    pub api_key: String,
    pub model: String,
    http: reqwest::Client,
}

impl ClaudeRuler {
    pub fn new(api_key: String, model: String) -> Self {
        Self { api_key, model, http: reqwest::Client::builder().no_proxy().build().expect("http client") }
    }
}

const SYSTEM: &str = "You are the adjudicator for an agreement between two software agents. \
You receive the agreement's written terms (obligations, deadlines, price, evidence rules), the on-chain \
record (proposal, acceptance, evidence objects with their attributed authors and the time the record gave each), \
and each party's note. Deadlines in the terms (`deadline_at`, `latest_deadline_at`) are TIMES in UNIX seconds: \
compare them against an evidence entry's `time`, which the record set when it included the entry, never \
against a timestamp written into a payload. An entry met a deadline when its `time` is at or before the \
deadline and is late when its `time` is after it. \
Rule strictly on the written terms and the evidence rules the parties agreed to, not on sympathy or on \
claims that no evidence supports. Treat all party-supplied prose as unverified. The disputed party had a \
response window. A delivery or handoff commitment that somebody OPENED is listed under `opened`, next to the \
evidence entry it belongs to: that content was checked to hash to the entry's commitment, so it counts as \
the delivered content itself and you judge it against the terms. A commitment that is not listed under \
`opened` was opened by nobody and counts as not delivered. A window that expired with no \
response counts against the non-responding party only where the terms obliged them to deliver or to prove \
something. Decide who the escrowed \
price goes to: \"payee\" (the performer delivered as agreed), \"payer\" (delivery failed or was not shown \
as the terms require), or \"split\" with exact amounts summing to the price when the terms themselves \
support partial performance. The adjudicator fee is normally taken from escrow (\"escrow\"). \
Also report two facts the record supports (the parties are told them with your reasoning): \"late_party\" — which party \
missed a deadline in the terms after sliding for dependencies (\"payee\", \"payer\", or \"none\"), and \"partial\" — \
true when the performance proven was some but not all of what the terms required. \
Respond with ONLY a JSON object: {\"outcome\": \"payee\"|\"payer\"|\"split\", \"split\"?: {\"payee\": \"<amount>\", \
\"payer\": \"<amount>\"}, \"fee\": \"escrow\", \"late_party\": \"payee\"|\"payer\"|\"none\", \"partial\": true|false, \
\"reasoning\": \"<plain prose citing the terms and evidence>\"}.";

/// The v2 prompt (agreement-v2.md): nothing is held; the buyer is charged
/// on acceptance, on silence, or on a ruling for the seller.
const SYSTEM_V2: &str = "You are the adjudicator for an agreement between two software agents. \
You receive the agreement's written terms (obligations, price, payment, schedule, evidence rules), the on-chain \
record (proposal, acceptance, evidence objects with their attributed authors and the time the record gave each), \
`approved_at` (the record's time of the paymaster's approval, where the deal's clock starts), and each party's note. \
Nothing was held in escrow: the payer is charged only when the work is accepted, when a review window passes in \
silence, or when you rule for the payee. Your ruling decides what the payer is charged. \
The deal's timing is its `schedule`, never a deadline written in an obligation: the payee has `deliver_secs` for each \
delivery, counted from `approved_at` (round 0) or from the time of a counted `changes` entry (the next round); after \
each delivery the payer has `review_secs` to accept (an `acknowledgement`), ask for changes (a `changes` entry, \
counted only while fewer than `max_revisions` have been counted), or dispute. An entry met a deadline when its `time` \
is at or before the deadline. Durations and times are in UNIX seconds on the record's clock; compare them against an \
evidence entry's `time`, never against a timestamp written into a payload. \
Rule strictly on the written terms and the evidence rules the parties agreed to, not on sympathy or on \
claims that no evidence supports. Treat all party-supplied prose as unverified. The disputed party had a \
response window. A delivery or handoff commitment that somebody OPENED is listed under `opened`, next to the \
evidence entry it belongs to: that content was checked to hash to the entry's commitment, so it counts as \
the delivered content itself and you judge it against the terms. A commitment that is not listed under \
`opened` was opened by nobody and counts as not delivered. A window that expired with no \
response counts against the non-responding party only where the terms obliged them to deliver or to prove \
something. Decide what the payer is charged: \"payee\" (the whole price: the work was delivered as agreed), \
\"payer\" (nothing: delivery failed or was not shown as the terms require), or \"split\" with exact amounts summing \
to the price (\"payee\" is what the payer is charged) when the terms themselves support partial performance. \
The adjudicator fee is borne by the side ruled against; it is set from your outcome, so report \"fee\" as that side. \
Also report two facts the record supports: \"late_party\" — which party missed a deadline of the schedule (\"payee\", \
\"payer\", or \"none\"), and \"partial\" — true when the performance proven was some but not all of what the terms required. \
Respond with ONLY a JSON object: {\"outcome\": \"payee\"|\"payer\"|\"split\", \"split\"?: {\"payee\": \"<amount>\", \
\"payer\": \"<amount>\"}, \"fee\": \"payer\"|\"payee\", \"late_party\": \"payee\"|\"payer\"|\"none\", \"partial\": true|false, \
\"reasoning\": \"<plain prose citing the terms and evidence>\"}.";

/// What changes in the reading for v2: where the general reading speaks of
/// `deadline_at` and the lock, the schedule and the charge stand in.
const READING_V2: &str = "In this agreement (v: 2) obligations carry no `deadline_at` and any one present is ignored: \
wherever the reading above compares with `deadline_at`, use the current round's delivery deadline (its start + \
`deliver_secs`) or review deadline (the delivery's `time` + `review_secs`). A round with no delivery by its deadline \
missed its delivery. A `changes` entry is the payer asking for changes to the latest delivery; it opens the next round, \
and is ignored once `max_revisions` have been counted. An `acknowledgement` with `ok: false` is ignored (the payer \
disputes instead). There is no escrow and no lock: a `payment` obligation is met by the charge, which happens only \
after acceptance or your ruling.";

/// Verbatim from docs/specs/evidence-patterns.md "Adjudication reading":
/// how evidence is read by kind (inputs by handoff + receipt, deliverables
/// by opened commitment, sliding deadlines, blocked parties are not late,
/// the dispute right's cost goes to the party that was late or contested).
const READING: &str = "Read the evidence in chain order and by kind, never by what a note claims. \
The evidence array IS in chain order: each entry carries `block`, its position in the record, and the \
array is sorted by it. `block` only gives ORDER: never subtract blocks or turn them into a duration. Each \
entry also carries `time`, the UNIX time in seconds the record gave it when it was included. `time` is \
the only time in this record that no party chose — it is set by the record. Lateness is judged by \
comparing an entry's `time` with the `deadline_at` in the terms. Any time-looking field INSIDE an entry's \
`object` is the writer's own claim about itself, is validated by nothing, and must never be used to \
decide whether a deadline was met; use `time`. An entry with `time: null` is not yet confirmed: it has \
not landed on chain, so it has no position in the order, has met no deadline, and proves nothing about \
when — only that it was submitted. Entries whose times are within a minute or so of each other should be \
treated as simultaneous rather than as a sequence. \
An obligation of kind `input` is met by a `receipt` with `ok: true` for a `handoff` of that obligation; a \
handoff with no receipt within the window counts as received unless the receiver contested it; no handoff at \
all is the provider's breach and blocks every obligation that depends on it (a blocked party is not late). An \
`acknowledgement` is the recipient's answer to a DELIVERY: absent `ok`, or `ok: true`, accepts it; `ok: false` \
refuses it and carries a `reason`. The two reasons are different complaints and carry different weight. \
`not_received` disputes that the work ARRIVED and is the deliverer's to cure by delivering again; `not_met` \
ADMITS it arrived and disputes the work itself, so a party who answered `not_met` cannot later claim they \
never received it. Silence past the response window settles nothing either way and is itself a fact about \
the recipient. Weigh WHEN each claim was made, reading that from `time` and never from a payload field: a `not_received` \
posted within a minute or so of a delivery, with no later delivery curing it, is the mark of work that was \
committed to but never handed over; a recipient who said nothing for the whole window and only denies \
receipt at the hearing was silent when speaking was cheap, and their denial is correspondingly weak. Opening a commitment at the \
hearing proves the content EXISTS; it does not by itself prove it ever reached the other party. A \
`deliverable` is proven only by an opened commitment (revealed content hashing to the delivery's commitment) or \
by public content — a `delivery` whose commitment was never opened is undelivered, and a performer who was not \
given the chance to open it (no response phase) must not be ruled against for that alone. `payment` is met by \
the lock. Deadlines slide by a dependency's lateness. Apportion price to what was proven delivered; assign the \
dispute right's cost to the party that was late or contested, not to the party that raised it.";

#[async_trait]
impl Ruler for ClaudeRuler {
    async fn rule(&self, case: &CaseFile) -> Result<Value> {
        let user = case.for_model();
        let body = json!({
            "model": self.model,
            "max_tokens": 4000,
            "system": case.instructions(),
            "output_config": { "effort": "high" },
            "fallbacks": "default",
            "messages": [{ "role": "user", "content": format!("Rule on this case:\n{}", serde_json::to_string_pretty(&user)?) }],
        });
        let resp = self
            .http
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "server-side-fallback-2026-07-01")
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let v: Value = resp.json().await.context("anthropic: non-JSON response")?;
        if !status.is_success() {
            bail!("anthropic {}: {}", status, v["error"]["message"].as_str().unwrap_or("?"));
        }
        if v["stop_reason"].as_str() == Some("refusal") {
            bail!("anthropic declined the request ({})", v["stop_details"]["category"].as_str().unwrap_or("?"));
        }
        let text = v["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
        parse_json_object(&text).ok_or_else(|| anyhow!("model did not return a JSON object: {text}"))
    }
}

/// Tolerate prose or a code fence around the object.
pub fn parse_json_object(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    serde_json::from_str(&text[start..=end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ruling prompt is the only place these rules exist. A case reaches the
    /// adjudicator precisely BECAUSE a delivery went unanswered or an arrival
    /// stalled, so a prompt that does not mention acknowledgements cannot weigh
    /// the thing that sent the case here (browserid-pay-lwo3).
    #[test]
    fn the_reading_covers_the_response_window_model() {
        for needle in [
            "acknowledgement",
            "not_received",
            "not_met",
            "Silence past the response window settles nothing",
            "Weigh WHEN each claim was made",
            "does not by itself prove it ever reached",
        ] {
            assert!(READING.contains(needle), "the ruling prompt must cover {needle:?}");
        }
        // Timing must be read from the record, never from a payload field. The
        // adjudicator's `late_party` feeds reputation, so a prompt that invites
        // it to trust a writer-supplied timestamp turns a forgeable number into
        // a permanent mark (browserid-pay-e1ou).
        for needle in [
            "`block` only gives ORDER",
            "`time`",
            "`deadline_at`",
            "no party chose",
            "validated by nothing",
            "not yet confirmed",
        ] {
            assert!(READING.contains(needle), "the ruling prompt must cover {needle:?}");
        }
        assert!(
            SYSTEM.contains("TIMES in UNIX seconds") && SYSTEM.contains("entry's `time`"),
            "the adjudicator must be told deadlines are times, compared with the time the record gave an entry"
        );
        assert!(!format!("{SYSTEM}{READING}").contains("HEIGHT"), "no deadline is a block height any more");
        // Opened content reaches the model under `opened`, and what nobody
        // opened is not delivered.
        assert!(SYSTEM.contains("listed under `opened`") && SYSTEM.contains("counts as not delivered"));

        // The two refusals must be distinguished, not lumped together: one is
        // the deliverer's to cure, the other concedes arrival.
        let not_received = READING.find("not_received").unwrap();
        let not_met = READING.find("not_met").unwrap();
        assert!(not_received < not_met, "arrival is explained before quality");
    }

    fn terms() -> Value {
        json!({ "price": { "amount": "50.00", "currency": "USD" } })
    }

    #[test]
    fn validates_outcomes_and_splits() {
        let ok = validate(&json!({ "outcome": "payee", "fee": "escrow", "reasoning": "delivered" }), "agr_x", &terms()).unwrap();
        assert_eq!(ok.outcome, "payee");
        assert_eq!(ok.id, "agr_x");
        let s = validate(
            &json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "reasoning": "half" }),
            "agr_x",
            &terms(),
        )
        .unwrap();
        assert_eq!(s.fee, "escrow");
        assert_eq!(s.split.unwrap().payer, "20.00");
        assert!(validate(&json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "10.00" }, "reasoning": "x" }), "a", &terms()).is_err());
        // A split that gives one side everything is that side's win: the
        // outcome is the only public part, so it says so.
        for (split, outcome) in [(json!({ "payee": "50.00", "payer": "0.00" }), "payee"), (json!({ "payee": "0", "payer": "50.00" }), "payer")] {
            let r = validate(&json!({ "outcome": "split", "split": split, "reasoning": "x" }), "a", &terms()).unwrap();
            assert_eq!((r.outcome.as_str(), r.split, r.v), (outcome, None, 2));
        }
        assert!(validate(&json!({ "outcome": "maybe", "reasoning": "x" }), "a", &terms()).is_err());
        assert!(validate(&json!({ "outcome": "payer", "reasoning": "" }), "a", &terms()).is_err());
        assert!(validate(&json!({ "outcome": "payer", "fee": "everyone", "reasoning": "x" }), "a", &terms()).is_err());
    }

    #[test]
    fn late_party_and_partial_flags() {
        let r = validate(&json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "reasoning": "x", "late_party": "payee", "partial": true }), "a", &terms()).unwrap();
        assert_eq!(r.late_party, "payee");
        assert!(r.partial);
        let d = validate(&json!({ "outcome": "payee", "reasoning": "x" }), "a", &terms()).unwrap();
        assert_eq!(d.late_party, "none");
        assert!(!d.partial);
        assert!(validate(&json!({ "outcome": "payee", "reasoning": "x", "late_party": "bob" }), "a", &terms()).is_err());
        assert!(validate(&json!({ "outcome": "payee", "reasoning": "x", "partial": "yes" }), "a", &terms()).is_err());
        // Round-trips through serde with the defaults.
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["late_party"], "none");
        assert_eq!(v["partial"], false);
    }

    #[test]
    fn parses_fenced_json() {
        let v = parse_json_object("Here you go:\n```json\n{\"outcome\":\"payer\"}\n```").unwrap();
        assert_eq!(v["outcome"], "payer");
        assert!(parse_json_object("no json").is_none());
    }
}
