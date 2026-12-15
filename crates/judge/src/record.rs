//! Reading one agreement from the record, the way the adjudicator trusts it.
//!
//! Only entries that have landed count (confirmed, with the record's time),
//! each read at its writer's own path and attributed to that writer, and
//! (all but the proposal) naming the agreement's id in their payload.

use anyhow::Result;
use chain::agreement as agr;
use chain::{ChainReader, ObjectView};
use serde_json::Value;

/// An agreement's proposal and who it names.
pub struct Agreement {
    pub proposal: Value,
    pub proposer: String,
    pub acceptor: String,
    /// The paymaster's record identity, from the proposal.
    pub paymaster: String,
    /// The adjudicator the agreement currently names: the one in the
    /// paymaster's `adjudicator` entry when it has replaced the original,
    /// else the proposal's.
    pub adjudicator: String,
    /// The acceptor's acceptance has landed.
    pub accepted: bool,
}

impl Agreement {
    /// A public proposal carries its terms in the open.
    pub fn public(&self) -> bool {
        self.proposal["mode"].as_str() == Some("public")
    }
    /// A `v: 2` proposal: paid at completion (agreement-v2.md).
    pub fn v2(&self) -> bool {
        self.proposal["v"].as_u64() == Some(2)
    }
    pub fn other_party(&self, who: &str) -> &str {
        if who == self.proposer { &self.acceptor } else { &self.proposer }
    }
}

/// The entry has landed: it is confirmed and the record gave it a time.
pub fn landed(o: &ObjectView) -> bool {
    o.confirmed && o.time.is_some()
}

fn names(o: &ObjectView, id: &str) -> bool {
    o.value["id"].as_str() == Some(id)
}

/// An identity usable as one path segment.
fn segment(s: &&str) -> bool {
    !s.is_empty() && !s.contains('/')
}

/// The agreement `id`, or `None` while the record has no landed proposal for
/// it (or one that names no acceptor or paymaster).
pub async fn read(reader: &dyn ChainReader, id: &str) -> Result<Option<Agreement>> {
    let Some(p) = agr::find_proposal(reader, id).await?.filter(landed) else { return Ok(None) };
    let v = p.value;
    let s = |ptr: &str| v.pointer(ptr).and_then(|x| x.as_str()).filter(segment).map(String::from);
    let (Some(proposer), Some(acceptor), Some(paymaster)) = (s("/parties/proposer"), s("/parties/acceptor"), s("/paymaster")) else {
        return Ok(None);
    };
    let accepted = agr::read_entry(reader, id, &acceptor, "acceptance").await?.is_some_and(|o| landed(&o) && names(&o, id));
    let replacement = agr::read_entry(reader, id, &paymaster, "adjudicator")
        .await?
        .filter(|o| landed(o) && names(o, id))
        .and_then(|o| o.value["to"].as_str().map(String::from));
    let adjudicator = replacement.or_else(|| s("/adjudicator")).unwrap_or_default();
    Ok(Some(Agreement { proposal: v, proposer, acceptor, paymaster, adjudicator, accepted }))
}

/// The paymaster the proposal names has written `committed`.
pub async fn committed(reader: &dyn ChainReader, id: &str, a: &Agreement) -> Result<bool> {
    Ok(agr::read_entry(reader, id, &a.paymaster, "committed").await?.is_some_and(|o| landed(&o) && names(&o, id)))
}

/// The paymaster's landed `approved` entry (agreement-v2), if any.
pub async fn approved(reader: &dyn ChainReader, id: &str, a: &Agreement) -> Result<Option<ObjectView>> {
    Ok(agr::read_entry(reader, id, &a.paymaster, "approved").await?.filter(|o| landed(o) && names(o, id)))
}

/// The dispute a case is about, once the money side is in place. v1
/// (escrow): the first landed dispute, once the paymaster's `committed` has
/// landed. v2: the first landed dispute ordered after the paymaster's
/// `approved`, unless its `paid` is ordered before that dispute (a charge
/// ends the deal's clock, agreement-v2.md).
pub async fn case_dispute<'a>(reader: &dyn ChainReader, id: &str, a: &Agreement, evidence: &'a [ObjectView]) -> Result<Option<&'a ObjectView>> {
    if !a.v2() {
        let Some(dispute) = first(evidence, "dispute", None) else { return Ok(None) };
        return Ok(committed(reader, id, a).await?.then_some(dispute));
    }
    let Some(approved) = approved(reader, id, a).await? else { return Ok(None) };
    let Some(dispute) = evidence.iter().find(|o| landed(o) && o.value["kind"].as_str() == Some("dispute") && o.block > approved.block) else {
        return Ok(None);
    };
    let paid = agr::read_entry(reader, id, &a.paymaster, "paid").await?.filter(|o| landed(o) && names(o, id));
    Ok(paid.map_or(true, |p| p.block > dispute.block).then_some(dispute))
}

/// Both parties' evidence in the record's order, read through the record's
/// time `through`: each entry names the agreement and, as `by`, its own
/// writer. Entries that have not landed stay in, last and unconfirmed, as
/// the model is told how to read them; they never open a case or trigger a
/// ruling.
pub async fn evidence(reader: &dyn ChainReader, id: &str, a: &Agreement, through: i64) -> Result<Vec<ObjectView>> {
    let all = agr::read_evidence(reader, id, &[&a.proposer, &a.acceptor]).await?;
    Ok(all
        .into_iter()
        .filter(|o| names(o, id) && o.value["by"].as_str() == Some(o.creator.as_str()))
        .filter(|o| !o.confirmed || o.time.is_some_and(|t| t <= through))
        .collect())
}

/// The first landed entry of `kind`, by `by` when given.
pub fn first<'a>(evidence: &'a [ObjectView], kind: &str, by: Option<&str>) -> Option<&'a ObjectView> {
    evidence.iter().find(|o| landed(o) && o.value["kind"].as_str() == Some(kind) && by.map_or(true, |b| o.creator == b))
}

/// Landed `delivery` and `handoff` entries: the ones that carry a commitment
/// somebody can open.
pub fn openable(evidence: &[ObjectView]) -> impl Iterator<Item = (&ObjectView, &str)> {
    evidence.iter().filter(|o| landed(o) && matches!(o.value["kind"].as_str(), Some("delivery" | "handoff"))).filter_map(|o| {
        let c = o.value["commitment"].as_str()?;
        Some((o, c))
    })
}

/// A paymaster's own listing, read by identity: landed, written by that
/// identity, and naming it.
async fn paymaster_listing(reader: &dyn ChainReader, identity: &str) -> Result<Option<Value>> {
    let listing = reader.get_object(&chain::listing_path("paymasters", identity), chain::LISTING_ID).await?;
    Ok(listing.filter(|o| landed(o) && o.creator == identity && o.value["identity"].as_str() == Some(identity)).map(|o| o.value))
}

/// The origin in a paymaster's listing, read by identity.
pub async fn paymaster_origin(reader: &dyn ChainReader, identity: &str) -> Result<Option<String>> {
    Ok(paymaster_listing(reader, identity)
        .await?
        .and_then(|l| l["origin"].as_str().map(|s| s.trim_end_matches('/').to_string()))
        .filter(|o| o.starts_with("https://") || o.starts_with("http://")))
}

/// The key a paymaster's copy of a ruling is sealed to: `sealing_key` in its
/// listing, when the listing names the scheme this adjudicator seals with.
pub async fn paymaster_sealing_key(reader: &dyn ChainReader, identity: &str) -> Result<Option<String>> {
    Ok(paymaster_listing(reader, identity)
        .await?
        .filter(|l| l["sealing_scheme"].as_str() == Some(chain::seal::SCHEME))
        .and_then(|l| l["sealing_key"].as_str().map(String::from)))
}
