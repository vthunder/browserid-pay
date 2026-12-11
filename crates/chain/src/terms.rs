//! The agreement terms' commitment (agreement-v1, "Terms").
//!
//! The terms are one flat object. For the commitment they are read as two
//! parts, each with its own salt:
//!
//! - **money**: `v`, `id`, `salt` (the terms' `money_salt`) and the money
//!   members below;
//! - **rest**: everything else.
//!
//! `commitment = H({ "money": H(money), "rest": H(rest) })`, with `H` =
//! `"sha256:" + hex(sha256(JCS(value)))`. One value is signed, so both parts
//! are agreed or neither is. The paymaster is given the money part and the
//! rest's hash: it can check the price it charges against what both parties
//! signed without reading what the deal is about.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// The members of the terms that make up the money part.
pub const MONEY_KEYS: [&str; 4] = ["price", "fees", "contribution", "latest_deadline_block"];

/// JCS for the subset we produce: sorted keys, no whitespace, integral
/// floats as integers.
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        // JCS prints an integral float as an integer (`1.0` is `1`).
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => serde_json::to_string(other).unwrap(),
    }
}

/// `sha256:` + hex over the canonical form of `v`.
pub fn hash(v: &Value) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(canonical(v).as_bytes())))
}

/// The money part of flat terms.
pub fn money_part(terms: &Value) -> Value {
    let mut m = Map::new();
    for k in ["v", "id"] {
        if let Some(v) = terms.get(k) { m.insert(k.into(), v.clone()); }
    }
    if let Some(s) = terms.get("money_salt") { m.insert("salt".into(), s.clone()); }
    for k in MONEY_KEYS {
        if let Some(v) = terms.get(k) { m.insert(k.into(), v.clone()); }
    }
    Value::Object(m)
}

/// Everything in flat terms that is not in the money part.
pub fn rest_part(terms: &Value) -> Value {
    let mut m = terms.as_object().cloned().unwrap_or_default();
    m.remove("money_salt");
    for k in MONEY_KEYS { m.remove(k); }
    Value::Object(m)
}

/// The commitment from the two parts' hashes.
pub fn combine(money_hash: &str, rest_hash: &str) -> String {
    hash(&json!({ "money": money_hash, "rest": rest_hash }))
}

/// The commitment over flat terms.
pub fn commitment(terms: &Value) -> String {
    combine(&hash(&money_part(terms)), &hash(&rest_part(terms)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms() -> Value {
        json!({ "v": 1, "id": "agr_t", "salt": "r", "money_salt": "m", "title": "ten summaries",
            "obligations": [{ "by": "b@y", "what": "deliver", "deadline_block": 9 }],
            "price": { "amount": "50.00", "currency": "USD" },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.5 },
            "latest_deadline_block": 9, "evidence": "ten files" })
    }

    #[test]
    fn the_parts_split_the_terms_and_share_nothing_private() {
        let t = terms();
        let money = money_part(&t);
        assert_eq!(money, json!({ "v": 1, "id": "agr_t", "salt": "m",
            "price": { "amount": "50.00", "currency": "USD" },
            "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
            "contribution": { "recipient": "fund@dsp.fyi", "percentage": 1.5 },
            "latest_deadline_block": 9 }));
        let rest = rest_part(&t);
        assert_eq!(rest["salt"], "r");
        for k in MONEY_KEYS { assert!(rest.get(k).is_none(), "{k} is in the money part only"); }
        assert!(rest.get("money_salt").is_none());
        assert!(money.get("title").is_none() && money.get("obligations").is_none());
    }

    #[test]
    fn a_change_to_either_part_changes_the_commitment() {
        let t = terms();
        let c = commitment(&t);
        let mut dearer = t.clone();
        dearer["price"]["amount"] = json!("60.00");
        assert_ne!(commitment(&dearer), c);
        let mut other = t.clone();
        other["title"] = json!("eleven summaries");
        assert_ne!(commitment(&other), c);
        // What the paymaster does: the money part plus the rest's hash.
        assert_eq!(combine(&hash(&money_part(&t)), &hash(&rest_part(&t))), c);
    }

    /// Pinned against the JS SDK (sdk/agreements/test/primitives.test.mjs
    /// asserts the same value for the same terms).
    #[test]
    fn the_commitment_matches_the_sdk() {
        assert_eq!(commitment(&terms()), "sha256:fac62a8e53eb065fdd101ee8e2f239d826b73ce96875fbef3dbcdd526ed574ce");
    }
}
