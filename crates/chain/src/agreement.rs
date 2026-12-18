//! Where an agreement's entries live on the record, and how a reader finds
//! and trusts them.
//!
//! An agreement's id is the hash of its proposal, and every writer has its
//! own place under it:
//!
//! | Entry      | Path                                   | ID         |
//! |------------|----------------------------------------|------------|
//! | proposal   | `/agreements/<id>/<proposer>/`         | `proposal` |
//! | acceptance | `/agreements/<id>/<acceptor>/`         | `acceptance` |
//! | evidence   | `/agreements/<id>/<party>/evidence/`   | `ev_…`     |
//! | committed, settled | `/agreements/<id>/<paymaster>/` | `committed`, `settled` |
//! | ruling     | `/agreements/<id>/<adjudicator>/`      | `ruling`   |
//!
//! The record only lets an identity write under its own name, so nobody can
//! put anything where another writer's entry belongs. A reader starts from
//! the proposal ([`find_proposal`]), learns the identities from it, and reads
//! every other entry only at its writer's own path ([`read_entry`],
//! [`read_evidence`]). Anything else under the agreement is ignored.

use crate::daemon::{ChainReader, ObjectView};
use anyhow::Result;
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The id of the agreement a proposal opens: `agr_` + base64url (no padding)
/// of the SHA-256 of the proposal payload's canonical JSON. The payload has
/// no `id` member of its own.
pub fn agreement_id(proposal: &Value) -> String {
    let digest = Sha256::digest(crate::terms::canonical(proposal).as_bytes());
    format!("agr_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest))
}

/// `agr_` followed by 43 base64url characters.
pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("agr_")
        .is_some_and(|rest| rest.len() == 43 && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// Everything about one agreement is under here.
pub fn root_path(id: &str) -> String {
    format!("/agreements/{id}/")
}

/// Where `identity` writes its own entries for an agreement (its proposal,
/// acceptance, lock or ruling). The identity is one path segment, verbatim.
pub fn writer_path(id: &str, identity: &str) -> String {
    format!("/agreements/{id}/{identity}/")
}

/// Where `identity` writes its evidence for an agreement.
pub fn evidence_path(id: &str, identity: &str) -> String {
    format!("/agreements/{id}/{identity}/evidence/")
}

/// The proposal of agreement `id`, or `None` when the record has none.
///
/// It is the object with ID `proposal` at `/agreements/<id>/<S>/` where `S`
/// is the proposer its payload names, the record attributes it to `S`, and
/// the id recomputed from its payload is `id`. Anything else called
/// `proposal` under the agreement is ignored.
pub async fn find_proposal(reader: &dyn ChainReader, id: &str) -> Result<Option<ObjectView>> {
    if !valid_id(id) {
        return Ok(None);
    }
    let found = reader.list_prefix(&root_path(id)).await?.into_iter().find(|o| {
        let Some(proposer) = o.value.pointer("/parties/proposer").and_then(|v| v.as_str()) else { return false };
        o.id == "proposal"
            && !proposer.is_empty()
            && !proposer.contains('/')
            && o.path == writer_path(id, proposer)
            && o.creator == proposer
            && agreement_id(&o.value) == id
    });
    Ok(found)
}

/// One entry (`acceptance`, `lock`, `ruling`, …) read at its writer's own
/// path. `None` when it is not there or the record attributes it to anyone
/// but `writer`.
pub async fn read_entry(reader: &dyn ChainReader, id: &str, writer: &str, entry: &str) -> Result<Option<ObjectView>> {
    let path = writer_path(id, writer);
    Ok(reader.get_object(&path, entry).await?.filter(|o| o.creator == writer))
}

/// One piece of evidence read at its writer's own evidence path, on the same
/// terms as [`read_entry`].
pub async fn read_evidence_entry(reader: &dyn ChainReader, id: &str, writer: &str, evidence_id: &str) -> Result<Option<ObjectView>> {
    let path = evidence_path(id, writer);
    Ok(reader.get_object(&path, evidence_id).await?.filter(|o| o.creator == writer))
}

/// The evidence the given writers posted for an agreement: each one's own
/// evidence path, keeping only what the record attributes to that writer,
/// together in the record's order. Entries that have not landed yet have no
/// place in that order and come last.
pub async fn read_evidence(reader: &dyn ChainReader, id: &str, writers: &[&str]) -> Result<Vec<ObjectView>> {
    let mut all = Vec::new();
    for (i, writer) in writers.iter().enumerate() {
        // The same identity named twice contributes once.
        if writers[..i].contains(writer) {
            continue;
        }
        let path = evidence_path(id, writer);
        all.extend(reader.list_prefix(&path).await?.into_iter().filter(|o| o.path == path && o.creator == *writer));
    }
    // The record's order: block, then place in the block. Ids say nothing
    // about order (a delivery and its acknowledgement can share a block).
    all.sort_by_key(ObjectView::order);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake(Mutex<Vec<ObjectView>>);
    impl Fake {
        fn put(&self, path: &str, id: &str, creator: &str, value: Value) {
            let mut objs = self.0.lock().unwrap();
            let block = objs.len() as u64 + 100;
            objs.push(ObjectView { path: path.into(), id: id.into(), creator: creator.into(), grantor: None, value, confirmed: true, block: Some(block), time: Some(1_800_000_000), position: None });
        }
        fn pending(&self, path: &str, id: &str, creator: &str, value: Value) {
            self.0.lock().unwrap().push(ObjectView { path: path.into(), id: id.into(), creator: creator.into(), grantor: None, value, confirmed: false, block: None, time: None, position: None });
        }
    }
    #[async_trait]
    impl ChainReader for Fake {
        async fn get_object(&self, path: &str, id: &str) -> Result<Option<ObjectView>> {
            Ok(self.0.lock().unwrap().iter().find(|o| o.path == path && o.id == id).cloned())
        }
        async fn list_prefix(&self, prefix: &str) -> Result<Vec<ObjectView>> {
            Ok(self.0.lock().unwrap().iter().filter(|o| o.path.starts_with(prefix)).cloned().collect())
        }
        async fn now(&self) -> Result<i64> {
            Ok(1_800_000_000)
        }
    }

    const ALICE: &str = "alice+agent@x.test";
    const BOB: &str = "bob+agent@y.test";

    fn proposal() -> Value {
        json!({ "v": 1, "mode": "commitment", "commitment": "sha256:c",
            "parties": { "proposer": ALICE, "acceptor": BOB },
            "roles": { "payer": ALICE, "payee": BOB },
            "adjudicator": "judge@dsp.test", "paymaster": "https://pay.test", "expires_at": 1_900_000_000 })
    }

    /// Pinned so another implementation can check itself against it: the id
    /// of exactly the proposal above.
    #[test]
    fn the_id_is_the_proposals_hash() {
        let id = agreement_id(&proposal());
        assert_eq!(id, "agr_4uoQAQgMXpez06-rastpFndhwXYtNiOR5_CyroYz9co");
        assert_eq!(id.len(), 47);
        assert!(valid_id(&id));
        // Member order is not part of it; any member's value is.
        let reordered: Value = serde_json::from_str(&format!(
            r#"{{"paymaster":"https://pay.test","v":1,"mode":"commitment","commitment":"sha256:c","roles":{{"payee":"{BOB}","payer":"{ALICE}"}},"parties":{{"acceptor":"{BOB}","proposer":"{ALICE}"}},"adjudicator":"judge@dsp.test","expires_at":1900000000}}"#
        )).unwrap();
        assert_eq!(agreement_id(&reordered), id);
        let mut other = proposal();
        other["commitment"] = json!("sha256:d");
        assert_ne!(agreement_id(&other), id);
    }

    #[test]
    fn an_id_is_agr_and_43_base64url_characters() {
        assert!(valid_id(&format!("agr_{}", "A".repeat(43))));
        assert!(valid_id(&format!("agr_{}", "a-_9".repeat(10) + "abc")));
        assert!(!valid_id(&format!("agr_{}", "A".repeat(42))));
        assert!(!valid_id(&format!("agr_{}", "A".repeat(44))));
        assert!(!valid_id(&format!("agx_{}", "A".repeat(43))));
        assert!(!valid_id(&format!("agr_{}/", "A".repeat(42))));
        assert!(!valid_id(&format!("agr_{}=", "A".repeat(42))));
        assert!(!valid_id("agr_test"));
        assert!(!valid_id(""));
    }

    #[test]
    fn every_writer_has_its_own_place() {
        assert_eq!(root_path("agr_x"), "/agreements/agr_x/");
        assert_eq!(writer_path("agr_x", ALICE), "/agreements/agr_x/alice+agent@x.test/");
        assert_eq!(evidence_path("agr_x", ALICE), "/agreements/agr_x/alice+agent@x.test/evidence/");
    }

    #[tokio::test]
    async fn the_proposal_is_found_at_its_proposers_path() {
        let p = proposal();
        let id = agreement_id(&p);
        let c = Fake::default();
        assert!(find_proposal(&c, &id).await.unwrap().is_none(), "nothing there yet");
        // Noise first, so finding the real one is not an accident of order.
        c.put(&writer_path(&id, "mallory@evil.test"), "proposal", "mallory@evil.test", json!({ "junk": true }));
        c.put(&evidence_path(&id, BOB), "ev_1", BOB, json!({ "kind": "delivery" }));
        c.put(&writer_path(&id, ALICE), "proposal", ALICE, p.clone());
        let found = find_proposal(&c, &id).await.unwrap().expect("found");
        assert_eq!(found.value, p);
        assert_eq!(found.creator, ALICE);
        assert!(find_proposal(&c, "agr_test").await.unwrap().is_none(), "a malformed id finds nothing");
    }

    #[tokio::test]
    async fn a_proposal_that_breaks_any_of_the_three_conditions_is_ignored() {
        let p = proposal();
        let id = agreement_id(&p);

        // The right payload under somebody else's path.
        let c = Fake::default();
        c.put(&writer_path(&id, "mallory@evil.test"), "proposal", "mallory@evil.test", p.clone());
        assert!(find_proposal(&c, &id).await.unwrap().is_none(), "path is not the named proposer's");

        // At the proposer's path, but the record attributes it to another.
        let c = Fake::default();
        c.put(&writer_path(&id, ALICE), "proposal", "mallory@evil.test", p.clone());
        assert!(find_proposal(&c, &id).await.unwrap().is_none(), "creator is not the proposer");

        // By the proposer, at the proposer's path, but a different payload
        // from the one this id is the hash of.
        let c = Fake::default();
        let mut other = p.clone();
        other["commitment"] = json!("sha256:other");
        c.put(&writer_path(&id, ALICE), "proposal", ALICE, other);
        assert!(find_proposal(&c, &id).await.unwrap().is_none(), "payload does not hash to the id");

        // The old flat place means nothing.
        let c = Fake::default();
        c.put(&root_path(&id), "proposal", ALICE, p.clone());
        assert!(find_proposal(&c, &id).await.unwrap().is_none(), "not under a writer's path");

        // The right object under another name is not the proposal.
        let c = Fake::default();
        c.put(&writer_path(&id, ALICE), "acceptance", ALICE, p);
        assert!(find_proposal(&c, &id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_entry_counts_only_at_its_writers_path_and_by_its_writer() {
        let id = agreement_id(&proposal());
        let c = Fake::default();
        assert!(read_entry(&c, &id, BOB, "acceptance").await.unwrap().is_none());
        // An acceptance under a stranger's path is not Bob's acceptance.
        c.put(&writer_path(&id, "carol@z.test"), "acceptance", "carol@z.test", json!({ "v": 1, "id": id }));
        assert!(read_entry(&c, &id, BOB, "acceptance").await.unwrap().is_none());
        c.put(&writer_path(&id, BOB), "acceptance", BOB, json!({ "v": 1, "id": id }));
        assert_eq!(read_entry(&c, &id, BOB, "acceptance").await.unwrap().unwrap().creator, BOB);

        // At the writer's path but attributed to someone else: not theirs.
        let c = Fake::default();
        c.put(&writer_path(&id, BOB), "acceptance", "carol@z.test", json!({ "v": 1, "id": id }));
        assert!(read_entry(&c, &id, BOB, "acceptance").await.unwrap().is_none());
        c.put(&evidence_path(&id, BOB), "ev_1", "carol@z.test", json!({ "kind": "delivery" }));
        assert!(read_evidence_entry(&c, &id, BOB, "ev_1").await.unwrap().is_none());
        c.put(&evidence_path(&id, BOB), "ev_2", BOB, json!({ "kind": "delivery" }));
        assert!(read_evidence_entry(&c, &id, BOB, "ev_2").await.unwrap().is_some());
        assert!(read_evidence_entry(&c, &id, ALICE, "ev_2").await.unwrap().is_none(), "it is Bob's, not Alice's");
    }

    #[tokio::test]
    async fn evidence_is_both_parties_own_entries_in_the_records_order() {
        let id = agreement_id(&proposal());
        let c = Fake::default();
        c.put(&evidence_path(&id, BOB), "ev_c", BOB, json!({ "kind": "delivery" }));
        c.put(&evidence_path(&id, ALICE), "ev_a", ALICE, json!({ "kind": "dispute" }));
        c.pending(&evidence_path(&id, ALICE), "ev_pending", ALICE, json!({ "kind": "acknowledgement" }));
        c.put(&evidence_path(&id, BOB), "ev_b", BOB, json!({ "kind": "response" }));
        // Noise: a stranger's evidence, an entry at a party's path the record
        // attributes to someone else, and something deeper than the evidence
        // path.
        c.put(&evidence_path(&id, "mallory@evil.test"), "ev_m", "mallory@evil.test", json!({ "kind": "delivery" }));
        c.put(&evidence_path(&id, BOB), "ev_forged", "mallory@evil.test", json!({ "kind": "delivery" }));
        c.put(&format!("{}deeper/", evidence_path(&id, BOB)), "ev_deep", BOB, json!({ "kind": "delivery" }));

        let ev = read_evidence(&c, &id, &[ALICE, BOB]).await.unwrap();
        let ids: Vec<&str> = ev.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, vec!["ev_c", "ev_a", "ev_b", "ev_pending"], "record order, pending last");

        // One party only, and the same party named twice.
        let bobs = read_evidence(&c, &id, &[BOB, BOB]).await.unwrap();
        assert_eq!(bobs.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), vec!["ev_c", "ev_b"]);
    }

    /// Two entries in one block are in the order the block carries them,
    /// whatever their ids: a delivery, then the acknowledgement of it.
    #[tokio::test]
    async fn evidence_in_one_block_is_in_the_blocks_order() {
        let id = agreement_id(&proposal());
        let c = Fake::default();
        let at = |path: String, eid: &str, who: &str, kind: &str, position: u32| ObjectView {
            path, id: eid.into(), creator: who.into(), grantor: None, value: json!({ "kind": kind }),
            confirmed: true, block: Some(7), time: Some(1_800_000_000), position: Some(position),
        };
        c.0.lock().unwrap().push(at(evidence_path(&id, ALICE), "ev_A", ALICE, "acknowledgement", 1));
        c.0.lock().unwrap().push(at(evidence_path(&id, BOB), "ev_z", BOB, "delivery", 0));
        let ev = read_evidence(&c, &id, &[ALICE, BOB]).await.unwrap();
        assert_eq!(ev.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), vec!["ev_z", "ev_A"]);
    }
}
