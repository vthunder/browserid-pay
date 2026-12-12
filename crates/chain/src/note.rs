//! A sealed note on an evidence entry (docs/specs/agreement-v1.md,
//! "Evidence"): on a private agreement the `note` of a dispute, a response
//! or any other entry is written as `note_sealed: { scheme, commitment,
//! parties }`, sealed to the parties' key ([`crate::ruling::parties_key`]).
//! Whoever holds the terms opens it: the two agents and the adjudicator.
//! The plaintext is the canonical JSON `{ note, salt }`; `commitment` is
//! `sha256:` + hex over those bytes. JS reference: `sealNote` / `openNote`
//! in `sdk/agreements/src/ruling.mjs`.

use crate::ruling::parties_key;
use crate::seal::SCHEME;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The note on evidence object `entry` of agreement `id` as a holder of
/// `terms` reads it: the clear `note`, or the sealed one opened and checked
/// against its commitment. `None` when there is none or it does not open.
pub fn read(entry: &Value, id: &str, terms: &Value) -> Option<String> {
    let Some(sealed) = entry.get("note_sealed") else {
        return entry.get("note").and_then(|n| n.as_str()).map(String::from);
    };
    if sealed.get("scheme").and_then(|s| s.as_str()) != Some(SCHEME) {
        return None;
    }
    let bytes = parties_key(id, terms)?.unseal(sealed.get("parties")?.as_str()?).ok()?;
    if sealed.get("commitment").and_then(|c| c.as_str()) != Some(&format!("sha256:{}", hex::encode(Sha256::digest(&bytes)))) {
        return None;
    }
    serde_json::from_slice::<Value>(&bytes).ok()?.get("note")?.as_str().map(String::from)
}

/// `entry` with a sealed note replaced by the note as [`read`] opens it (or
/// a placeholder when it does not open), for a reader that holds the terms.
pub fn opened(entry: &Value, id: &str, terms: &Value) -> Value {
    let mut out = entry.clone();
    if let Some(obj) = out.as_object_mut().filter(|o| o.contains_key("note_sealed")) {
        obj.remove("note_sealed");
        let note = read(entry, id, terms).unwrap_or_else(|| "(a sealed note that does not open with these terms)".into());
        obj.insert("note".into(), Value::String(note));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal;
    use crate::terms::canonical;
    use serde_json::json;

    fn sealed_note(id: &str, terms: &Value, note: &str) -> Value {
        let bytes = canonical(&json!({ "note": note, "salt": "c2FsdA" }));
        let key = parties_key(id, terms).unwrap();
        json!({ "v": 1, "id": id, "kind": "dispute", "note_sealed": {
            "scheme": SCHEME,
            "commitment": format!("sha256:{}", hex::encode(Sha256::digest(bytes.as_bytes()))),
            "parties": seal::seal_to(&key.public_b64(), bytes.as_bytes()).unwrap(),
        } })
    }

    #[test]
    fn a_holder_of_the_terms_reads_the_note() {
        let terms = json!({ "salt": "dGVybXM" });
        let e = sealed_note("agr_x", &terms, "only half arrived");
        assert_eq!(read(&e, "agr_x", &terms).as_deref(), Some("only half arrived"));
        assert_eq!(opened(&e, "agr_x", &terms)["note"], json!("only half arrived"));
        assert!(opened(&e, "agr_x", &terms).get("note_sealed").is_none());
        // Other terms, another agreement, a changed commitment: nothing.
        assert_eq!(read(&e, "agr_x", &json!({ "salt": "b3RoZXI" })), None);
        assert_eq!(read(&e, "agr_y", &terms), None);
        let mut bad = e.clone();
        bad["note_sealed"]["commitment"] = json!("sha256:00");
        assert_eq!(read(&bad, "agr_x", &terms), None);
        // A clear note is read as it is.
        assert_eq!(read(&json!({ "note": "clear" }), "agr_x", &terms).as_deref(), Some("clear"));
    }
}
