//! A sealed ruling (docs/specs/agreement-v1.md, "ruling", `v: 2`).
//!
//! The entry on the record says who won and nothing else: `outcome` is
//! `payee`, `payer` or `split`. The reasons, and for a split the amounts,
//! are one JSON plaintext sealed twice with `sealed-mlkem768-v1`: once to
//! the paymaster's published sealing key, once to a key both parties derive
//! from the terms they hold. The entry carries the hash of the plaintext
//! bytes, so each reader can check it was told what the others were told.
//!
//! The adjudicator composes ([`compose`]); the paymaster and the parties
//! open ([`open`]). JS reference: `sdk/agreements/src/ruling.mjs`.

use crate::seal::{self, SealKey, SEED_LEN};
use crate::terms::canonical;
use hkdf::Hkdf;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The `v` of a ruling whose reasons and amounts are sealed. `v: 1` rulings
/// carry them in the clear and are read as they are.
pub const VERSION: u64 = 2;
const PARTIES_INFO: &[u8] = b"agreement.v1 ruling seal";

/// The commitment on the record: `sha256:` + hex over the plaintext bytes
/// exactly as they were sealed (canonical JSON).
fn commitment(plaintext: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(plaintext)))
}

/// Which copy of the sealed plaintext to open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Copy {
    Parties,
    Paymaster,
}

/// Why a sealed ruling was not opened. `code` is stable; `detail` is prose.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub code: &'static str,
    pub detail: String,
}

fn refused(code: &'static str, detail: impl Into<String>) -> Refused {
    Refused { code, detail: detail.into() }
}

/// Is this ruling entry a sealed one? Anything that says `v >= 2` or carries
/// `sealed` is read as sealed, and its clear members other than the public
/// ones are ignored.
pub fn is_sealed(entry: &Value) -> bool {
    entry.get("sealed").is_some() || entry.get("v").and_then(|v| v.as_u64()).is_some_and(|v| v >= VERSION)
}

/// What anyone may be shown of a ruling entry, of either version: `v`, `id`,
/// `outcome`, `considered`. Never the reasons, the amounts or the boxes.
pub fn public_part(entry: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in ["v", "id", "outcome", "considered"] {
        if let Some(v) = entry.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// The key the parties' copy is sealed to: an ML-KEM-768 key pair whose seed
/// is HKDF-SHA256(ikm = the terms' `salt`, salt = the agreement id, info =
/// `"agreement.v1 ruling seal"`, 64 bytes). Whoever holds the private terms
/// can derive it: the two agents, and the adjudicator that seals to it.
/// `None` when the terms carry no salt.
pub fn parties_key(id: &str, terms: &Value) -> Option<SealKey> {
    let salt = terms.get("salt")?.as_str().filter(|s| !s.is_empty())?;
    let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), salt.as_bytes());
    let mut seed = [0u8; SEED_LEN];
    hk.expand(PARTIES_INFO, &mut seed).expect("64 bytes is a valid HKDF length");
    Some(SealKey::from_secret(seed))
}

/// The ruling entry for `plain`, the sealed plaintext: `{ v: 2, id, salt,
/// outcome, split?, fee, reasoning, late_party, partial }`.
///
/// `parties` is the key from [`parties_key`]; `None` for a public proposal,
/// whose salt is on the record, so no key derived from it is private and no
/// parties' copy is written. `paymaster_key` is the `sealing_key` in the
/// paymaster's listing.
pub fn compose(plain: &Value, considered: &Value, parties: Option<&SealKey>, paymaster_key: &str) -> anyhow::Result<Value> {
    let bytes = canonical(plain);
    let mut sealed = json!({
        "scheme": seal::SCHEME,
        "commitment": commitment(bytes.as_bytes()),
        "paymaster": seal::seal_to(paymaster_key, bytes.as_bytes())?,
        "paymaster_key": seal::key_id_of(paymaster_key)?,
    });
    if let Some(k) = parties {
        sealed["parties"] = json!(seal::seal_to(&k.public_b64(), bytes.as_bytes())?);
    }
    Ok(json!({ "v": VERSION, "id": plain["id"], "outcome": plain["outcome"], "considered": considered, "sealed": sealed }))
}

/// The ruling entry for a public agreement: `plain` in the clear at `v: 1`,
/// without its salt (there is no commitment to protect), with `considered`.
pub fn clear(plain: &Value, considered: &Value) -> Value {
    let mut v = plain.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("salt");
        o.insert("v".into(), json!(1));
        o.insert("considered".into(), considered.clone());
    }
    v
}

/// Open one copy of a sealed ruling for agreement `id` and check it against
/// what the entry says in public. Returns the plaintext.
///
/// | `code` | When |
/// |---|---|
/// | `ruling_unreadable` | no such copy, another scheme, sealed to another key, or it does not open to JSON |
/// | `ruling_commitment_mismatch` | the opened bytes do not hash to `sealed.commitment` |
/// | `ruling_contradiction` | the plaintext names another agreement or another outcome, or carries amounts when the outcome is not `split` (or none, or a zero side, when it is) |
pub fn open(entry: &Value, id: &str, copy: Copy, key: &SealKey) -> Result<Value, Refused> {
    let sealed = entry.get("sealed").filter(|s| s.is_object()).ok_or_else(|| refused("ruling_unreadable", "the ruling carries no sealed part"))?;
    if sealed["scheme"].as_str() != Some(seal::SCHEME) {
        return Err(refused("ruling_unreadable", format!("sealing scheme {} is not {}", sealed["scheme"], seal::SCHEME)));
    }
    let name = match copy {
        Copy::Parties => "parties",
        Copy::Paymaster => "paymaster",
    };
    if copy == Copy::Paymaster && sealed["paymaster_key"].as_str() != Some(key.key_id().as_str()) {
        return Err(refused("ruling_unreadable", format!("sealed to the key {}; the current one is {}", sealed["paymaster_key"], key.key_id())));
    }
    let boxed = sealed[name].as_str().ok_or_else(|| refused("ruling_unreadable", format!("the ruling carries no copy for the {name}")))?;
    let bytes = key.unseal(boxed).map_err(|e| refused("ruling_unreadable", format!("the {name} copy does not open: {e}")))?;
    if sealed["commitment"].as_str() != Some(commitment(&bytes).as_str()) {
        return Err(refused("ruling_commitment_mismatch", "the sealed ruling does not hash to the commitment on the record"));
    }
    let plain: Value = serde_json::from_slice(&bytes).map_err(|e| refused("ruling_unreadable", format!("the {name} copy is not JSON: {e}")))?;
    if entry["id"].as_str() != Some(id) || plain["id"].as_str() != Some(id) {
        return Err(refused("ruling_contradiction", "the sealed ruling is for another agreement"));
    }
    let outcome = plain["outcome"].as_str().unwrap_or("");
    if !matches!(outcome, "payee" | "payer" | "split") || entry["outcome"].as_str() != Some(outcome) {
        return Err(refused("ruling_contradiction", format!("the record says {}; the sealed ruling says {}", entry["outcome"], plain["outcome"])));
    }
    // A split that leaves one side nothing is a `payee` or `payer` ruling
    // under another name: the public outcome must say which it was.
    let zero = |v: &Value| v.as_str().is_none_or(|s| s.chars().all(|c| c == '0' || c == '.'));
    match (outcome, plain.get("split").filter(|s| !s.is_null())) {
        ("split", None) => Err(refused("ruling_contradiction", "a split with no amounts")),
        ("split", Some(s)) if zero(&s["payee"]) || zero(&s["payer"]) => Err(refused("ruling_contradiction", "a split that gives one side nothing")),
        ("payee" | "payer", Some(_)) => Err(refused("ruling_contradiction", format!("the record says {outcome}; the sealed ruling carries a split"))),
        _ => Ok(plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "agr_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn terms() -> Value {
        json!({ "v": 1, "salt": "c2FsdA", "price": { "amount": "50.00", "currency": "USD" } })
    }
    fn plain(outcome: &str) -> Value {
        let mut p = json!({ "v": 2, "id": ID, "salt": "bm9uY2U", "outcome": outcome, "fee": "escrow",
            "reasoning": "six of ten were shown delivered", "late_party": "none", "partial": outcome == "split" });
        if outcome == "split" {
            p["split"] = json!({ "payee": "30.00", "payer": "20.00" });
        }
        p
    }
    fn paymaster() -> SealKey {
        SealKey::from_secret([5u8; 64])
    }
    fn entry(outcome: &str) -> Value {
        let considered = json!({ "through": 1_800_000_000, "opened": [] });
        compose(&plain(outcome), &considered, parties_key(ID, &terms()).as_ref(), &paymaster().public_b64()).unwrap()
    }

    #[test]
    fn the_entry_says_who_won_and_nothing_else() {
        for outcome in ["payee", "payer", "split"] {
            let e = entry(outcome);
            let mut keys: Vec<&str> = e.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort();
            assert_eq!(keys, ["considered", "id", "outcome", "sealed", "v"]);
            assert_eq!((e["v"].as_u64(), e["outcome"].as_str()), (Some(2), Some(outcome)));
            assert!(is_sealed(&e));
            let text = e.to_string();
            for secret in ["six of ten", "30.00", "20.00", "reasoning", "late_party"] {
                assert!(!text.contains(secret), "{secret} is in the clear");
            }
            assert_eq!(public_part(&e), json!({ "v": 2, "id": ID, "outcome": outcome, "considered": e["considered"] }));
        }
    }

    #[test]
    fn each_party_and_the_paymaster_open_the_same_thing_and_a_stranger_cannot() {
        for outcome in ["payee", "payer", "split"] {
            let e = entry(outcome);
            // Either party derives the key from the terms it holds.
            let party = parties_key(ID, &terms()).unwrap();
            assert_eq!(open(&e, ID, Copy::Parties, &party).unwrap(), plain(outcome));
            assert_eq!(open(&e, ID, Copy::Paymaster, &paymaster()).unwrap(), plain(outcome));
            // Other terms, another agreement's id, or any other key: nothing.
            let mut other = terms();
            other["salt"] = json!("b3RoZXI");
            for stranger in [parties_key(ID, &other).unwrap(), parties_key("agr_other", &terms()).unwrap(), SealKey::from_secret([9u8; 64])] {
                assert_eq!(open(&e, ID, Copy::Parties, &stranger).unwrap_err().code, "ruling_unreadable");
                assert_eq!(open(&e, ID, Copy::Paymaster, &stranger).unwrap_err().code, "ruling_unreadable");
            }
            // Neither reader's key opens the other's copy.
            let mut swapped = e.clone();
            swapped["sealed"]["parties"] = e["sealed"]["paymaster"].clone();
            assert_eq!(open(&swapped, ID, Copy::Parties, &party).unwrap_err().code, "ruling_unreadable");
        }
        assert!(parties_key(ID, &json!({ "v": 1 })).is_none(), "terms with no salt give no key");
    }

    /// The vector the JS SDK made (`sdk/agreements/test/fixtures`): the same
    /// key derived from the same terms, both copies open here, and the
    /// commitment is the one both sides compute.
    #[test]
    fn opens_what_the_sdk_sealed() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
        use base64::Engine;
        let v: Value = serde_json::from_str(include_str!("../../../sdk/agreements/test/fixtures/ruling-v2.json")).unwrap();
        let id = v["id"].as_str().unwrap();
        let party = parties_key(id, &v["terms"]).unwrap();
        assert_eq!(party.public_b64(), v["parties_key"].as_str().unwrap());
        let seed: [u8; SEED_LEN] = B64.decode(v["paymaster_secret"].as_str().unwrap()).unwrap().try_into().unwrap();
        let paymaster = SealKey::from_secret(seed);
        assert_eq!(v["entry"]["sealed"]["paymaster_key"], paymaster.key_id());
        assert_eq!(open(&v["entry"], id, Copy::Parties, &party).unwrap(), v["plain"]);
        assert_eq!(open(&v["entry"], id, Copy::Paymaster, &paymaster).unwrap(), v["plain"]);
        // What Rust would seal hashes to the same commitment.
        let again = compose(&v["plain"], &v["entry"]["considered"], Some(&party), &paymaster.public_b64()).unwrap();
        assert_eq!(again["sealed"]["commitment"], v["entry"]["sealed"]["commitment"]);
        assert_eq!(public_part(&again), public_part(&v["entry"]));
    }

    #[test]
    fn a_public_proposal_gets_no_parties_copy() {
        let e = compose(&plain("payer"), &json!({}), None, &paymaster().public_b64()).unwrap();
        assert!(e["sealed"].get("parties").is_none());
        assert_eq!(open(&e, ID, Copy::Parties, &parties_key(ID, &terms()).unwrap()).unwrap_err().code, "ruling_unreadable");
        assert!(open(&e, ID, Copy::Paymaster, &paymaster()).is_ok());
    }

    /// The commitment is what lets each reader know the others were told
    /// the same: a copy that says something else does not hash to it.
    #[test]
    fn a_copy_that_differs_from_the_commitment_is_refused() {
        let e = entry("split");
        let party = parties_key(ID, &terms()).unwrap();
        // The paymaster is sent other amounts than the parties.
        let mut other = plain("split");
        other["split"] = json!({ "payee": "45.00", "payer": "5.00" });
        let mut forked = e.clone();
        forked["sealed"]["paymaster"] = json!(seal::seal_to(&paymaster().public_b64(), canonical(&other).as_bytes()).unwrap());
        assert_eq!(open(&forked, ID, Copy::Paymaster, &paymaster()).unwrap_err().code, "ruling_commitment_mismatch");
        assert!(open(&forked, ID, Copy::Parties, &party).is_ok(), "the parties' copy is still the committed one");
        // A changed commitment fails both.
        let mut changed = e.clone();
        changed["sealed"]["commitment"] = json!(crate::terms::hash(&other));
        assert_eq!(open(&changed, ID, Copy::Parties, &party).unwrap_err().code, "ruling_commitment_mismatch");
        assert_eq!(open(&changed, ID, Copy::Paymaster, &paymaster()).unwrap_err().code, "ruling_commitment_mismatch");
    }

    #[test]
    fn a_sealed_result_that_contradicts_the_public_one_is_refused() {
        let code = |e: &Value| open(e, ID, Copy::Paymaster, &paymaster()).unwrap_err().code;
        // The record says the payee won; the sealed ruling splits.
        let mut e = entry("split");
        e["outcome"] = json!("payee");
        assert_eq!(code(&e), "ruling_contradiction");
        // Sealed for another agreement.
        let mut e = entry("payee");
        e["id"] = json!("agr_other");
        assert_eq!(code(&e), "ruling_contradiction");
        let sealed_as = |p: &Value| compose(p, &json!({}), None, &paymaster().public_b64()).unwrap();
        // Amounts on a ruling that is not a split; none on one that is; and
        // a "split" that is really all to one side.
        let mut p = plain("payee");
        p["split"] = json!({ "payee": "30.00", "payer": "20.00" });
        assert_eq!(code(&sealed_as(&p)), "ruling_contradiction");
        let mut p = plain("split");
        p.as_object_mut().unwrap().remove("split");
        assert_eq!(code(&sealed_as(&p)), "ruling_contradiction");
        let mut p = plain("split");
        p["split"] = json!({ "payee": "50.00", "payer": "0.00" });
        assert_eq!(code(&sealed_as(&p)), "ruling_contradiction");
        // Sealed to a key the paymaster no longer holds.
        let e = entry("payer");
        let err = open(&e, ID, Copy::Paymaster, &SealKey::from_secret([6u8; 64])).unwrap_err();
        assert_eq!(err.code, "ruling_unreadable");
        assert!(err.detail.contains(&paymaster().key_id()), "{}", err.detail);
        // A v1 ruling is not sealed and is not opened.
        let v1 = json!({ "v": 1, "id": ID, "outcome": "payee", "reasoning": "in the clear" });
        assert!(!is_sealed(&v1));
        assert_eq!(code(&v1), "ruling_unreadable");
    }
}
