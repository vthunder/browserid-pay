//! The Dulybound record behind the same two traits the services already use.
//!
//! The services read objects at paths (`/agreements/<id>/<writer>/…`) and
//! submit signed writes. The record keeps a deal as a list of signed entries,
//! checks each against the deal's rules, and refuses what does not fit. Here a
//! deal's entries are shown as those objects, and a write becomes an entry.
//! Everything read is checked against the log when a [`Trust`] is given.
//!
//! Two things differ from the old record and matter to callers:
//! - `value` comes back in canonical key order: compare JSON by value, never
//!   by its text.
//! - Entries of one deal often share a second: order by [`ObjectView::order`],
//!   never by time.

use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use record_client::{Client, Read, View};
use record_core::deal::{Entry, Kind};
use record_core::signed::Signed;
use record_core::Trust;
use serde_json::{json, Value};

use crate::daemon::{ChainReader, ChainWriter, ObjectView};
use crate::identity::{Identity, WriteSpec};

/// Is `audience` a record's address (and not an SBO repo URI)?
pub fn is_record(audience: &str) -> bool {
    audience.starts_with("https://") || audience.starts_with("http://")
}

/// The scopes a service's grant for `audience` carries: one for the record,
/// `sbo` for an SBO repo.
pub fn scopes(audience: &str, sbo: &[&str]) -> Vec<String> {
    if is_record(audience) { vec!["record:write".to_owned()] } else { sbo.iter().map(|s| (*s).to_owned()).collect() }
}

const EVIDENCE: [Kind; 8] = [Kind::Delivery, Kind::Acknowledgement, Kind::Changes, Kind::Dispute, Kind::Response, Kind::ReplaceAdjudicator, Kind::Handoff, Kind::Receipt];

fn kind_name(kind: Kind) -> String {
    serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn kind_named(name: &str) -> Option<Kind> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

/// `/agreements/<id>/<writer>/[evidence/]` → (deal, writer, evidence?).
fn place(path: &str) -> Option<(&str, &str, bool)> {
    let rest = path.strip_prefix("/agreements/")?;
    let mut parts = rest.split('/');
    let (deal, writer) = (parts.next()?, parts.next()?);
    let tail: Vec<&str> = parts.collect();
    match tail.as_slice() {
        [""] => Some((deal, writer, false)),
        ["evidence", ""] => Some((deal, writer, true)),
        _ => None,
    }
}

/// Whose signatures every state read from the record must carry, from
/// `RECORD_TRUST`: verifier keys separated by `;`, the log's first, then
/// each countersigner's. `None` when it is unset.
pub fn trust_from_env() -> Result<Option<Trust>> {
    let Ok(keys) = std::env::var("RECORD_TRUST") else { return Ok(None) };
    let keys: Vec<&str> = keys.split(';').map(str::trim).filter(|k| !k.is_empty()).collect();
    let (log, rest) = keys.split_first().ok_or_else(|| anyhow!("RECORD_TRUST names no key"))?;
    Ok(Some(Trust::new(log, rest).map_err(|e| anyhow!("RECORD_TRUST: {e}"))?))
}

/// The reader and writer for the record at `audience`, or `None` when
/// `audience` is an SBO repo. Outside `dev`, `RECORD_TRUST` must be set:
/// a service does not act on entries it has not checked against the log.
pub fn open(audience: &str, identity: Arc<Identity>, dev: bool) -> Result<Option<(Arc<dyn ChainReader>, Arc<dyn ChainWriter>)>> {
    if !is_record(audience) {
        return Ok(None);
    }
    let trust = trust_from_env()?;
    if trust.is_none() {
        if !dev {
            bail!("RECORD_TRUST is not set: the record's log key and its countersigners' keys");
        }
        tracing::warn!("RECORD_TRUST is not set: what is read from the record is not checked (dev only)");
    }
    Ok(Some((Arc::new(RecordReader::new(audience, identity, trust)), Arc::new(RecordWriter::new(audience)))))
}

/// The entry a write stands for.
pub fn entry_of(spec: &WriteSpec, by: &str) -> Result<Entry> {
    let (deal, writer, evidence) = place(&spec.path).ok_or_else(|| anyhow!("the record keeps deals only, not {}", spec.path))?;
    if writer != by {
        bail!("{by} writes at its own place, not {writer}'s");
    }
    let mut body: Value = serde_json::from_slice(&spec.payload).context("a write's payload is JSON")?;
    let kind = if evidence {
        let name = body.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned();
        body["ev"] = Value::String(spec.id.clone());
        kind_named(&name).filter(|k| EVIDENCE.contains(k)).ok_or_else(|| anyhow!("not evidence the record knows: {name}"))?
    } else {
        kind_named(&spec.id).filter(|k| !EVIDENCE.contains(k) && *k != Kind::Proposal).ok_or_else(|| anyhow!("not an entry a service writes: {}", spec.id))?
    };
    Ok(Entry { v: 1, deal: Some(deal.to_owned()), kind, by: by.to_owned(), body })
}

/// One entry as the object the services read at its writer's place.
fn object_of(deal: &str, e: &Read) -> ObjectView {
    let kind = e.entry.kind;
    let evidence = EVIDENCE.contains(&kind);
    let mut value = e.entry.body.clone();
    let mut id = kind_name(kind);
    if let Some(body) = value.as_object_mut() {
        if kind != Kind::Proposal {
            body.insert("id".into(), json!(deal));
        }
        if evidence {
            id = body.remove("ev").and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| format!("ev_{}", e.n));
            body.insert("kind".into(), json!(kind_name(kind)));
            body.insert("by".into(), json!(e.entry.by));
            body.entry("v").or_insert(json!(1));
            if kind == Kind::Receipt {
                if let Some(handoff) = body.remove("handoff_ev") {
                    body.insert("handoff".into(), handoff);
                }
            }
        }
    }
    ObjectView {
        path: format!("/agreements/{deal}/{}/{}", e.entry.by, if evidence { "evidence/" } else { "" }),
        id,
        creator: e.entry.by.clone(),
        grantor: Some(e.person.clone()).filter(|p| !p.is_empty() && *p != e.entry.by),
        value,
        confirmed: true,
        // The entry's place in the log is its place in the record's order.
        block: Some(e.index),
        time: Some((e.time_ms / 1000) as i64),
        position: Some(0),
    }
}

fn objects_of(view: &View) -> Vec<ObjectView> {
    view.entries.iter().map(|e| object_of(&view.id, e)).collect()
}

/// Reads as `identity`: the record shows a deal to its parties and to the
/// services it names.
pub struct RecordReader {
    client: Client,
    identity: Arc<Identity>,
    audience: String,
}

impl RecordReader {
    /// `url` is the record's address, which is also the audience grants
    /// name. Without `trust` nothing read is checked: for tests only.
    pub fn new(url: &str, identity: Arc<Identity>, trust: Option<Trust>) -> Self {
        let audience = url.trim_end_matches('/').to_owned();
        Self { client: Client::new(&audience, trust), identity, audience }
    }

    async fn deal(&self, id: &str) -> Result<Option<View>> {
        let me = self.identity.presentation_for(&self.audience).await?;
        match self.client.deal(&me, id, None, 0).await {
            Ok(view) => Ok(Some(view)),
            Err(e) if matches!(e.rule(), Some("no_deal")) => Ok(None),
            Err(e) => Err(anyhow!("reading {id} from the record: {e}")),
        }
    }
}

#[async_trait]
impl ChainReader for RecordReader {
    async fn get_object(&self, path: &str, id: &str) -> Result<Option<ObjectView>> {
        let Some((deal, _, _)) = place(path) else { return Ok(None) };
        let Some(view) = self.deal(deal).await? else { return Ok(None) };
        Ok(objects_of(&view).into_iter().find(|o| o.path == path && o.id == id))
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<ObjectView>> {
        let Some(rest) = prefix.strip_prefix("/agreements/") else { return Ok(Vec::new()) };
        if rest.is_empty() {
            // Every deal this identity is a party to or is named in.
            let me = self.identity.presentation_for(&self.audience).await?;
            let mut out = Vec::new();
            for listed in self.client.deals(&me).await.map_err(|e| anyhow!("listing deals: {e}"))? {
                if let Some(view) = self.deal(&listed.id).await? {
                    out.extend(objects_of(&view));
                }
            }
            return Ok(out);
        }
        let deal = rest.split('/').next().unwrap_or_default();
        let Some(view) = self.deal(deal).await? else { return Ok(Vec::new()) };
        Ok(objects_of(&view).into_iter().filter(|o| o.path.starts_with(prefix)).collect())
    }

    async fn now(&self) -> Result<i64> {
        Ok((self.client.now_ms().await.map_err(|e| anyhow!("the record's clock: {e}"))? / 1000) as i64)
    }
}

/// Writes what [`Identity::sign_write`] signed for a record: a signed entry.
pub struct RecordWriter {
    client: Client,
}

impl RecordWriter {
    pub fn new(url: &str) -> Self {
        Self { client: Client::new(url, None) }
    }
}

#[async_trait]
impl ChainWriter for RecordWriter {
    async fn submit(&self, wire: Vec<u8>) -> Result<String> {
        let signed: Signed = serde_json::from_slice(&wire).context("not a signed entry")?;
        let placed = self.client.write(&signed, None).await.map_err(|e| match e.rule() {
            Some(rule) => anyhow!("the record refused the entry ({rule}): {e}"),
            None => anyhow!("writing to the record: {e}"),
        })?;
        Ok(format!("{}:{}", placed.deal, placed.n))
    }
}

/// Signs `spec` as an entry for the record at `audience`.
pub fn sign_entry(spec: &WriteSpec, by: &str, presentation: &str, access_seed: &[u8; 32]) -> Result<Vec<u8>> {
    let signed = record_client::sign(&entry_of(spec, by)?, presentation, access_seed).map_err(|e| anyhow!("{e}"))?;
    Ok(serde_json::to_vec(&signed)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEAL: &str = "agr_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn spec(path: String, id: &str, payload: Value) -> WriteSpec {
        WriteSpec { path, id: id.into(), schema: String::new(), payload: serde_json::to_vec(&payload).unwrap() }
    }

    #[test]
    fn a_services_write_becomes_an_entry_and_reads_back_as_the_same_object() {
        let e = entry_of(&spec(format!("/agreements/{DEAL}/pay@example.com/"), "approved", json!({ "v": 2, "id": DEAL, "held": false })), "pay@example.com").unwrap();
        assert_eq!((e.kind, e.deal.as_deref()), (Kind::Approved, Some(DEAL)));
        let read = Read { n: 2, person: "pay@example.com".into(), index: 7, time_ms: 1_800_000_000_500, entry: e.clone(), signed: Signed { entry: String::new(), presentation: String::new(), signature: String::new() } };
        let o = object_of(DEAL, &read);
        assert_eq!((o.path.as_str(), o.id.as_str(), o.creator.as_str(), o.grantor.clone()), (format!("/agreements/{DEAL}/pay@example.com/").as_str(), "approved", "pay@example.com", None));
        assert_eq!((o.block, o.time, o.value["held"].clone()), (Some(7), Some(1_800_000_000), json!(false)));

        // Evidence keeps its own id and says its kind and writer.
        let e = entry_of(&spec(format!("/agreements/{DEAL}/a@example.com/evidence/"), "ev_1", json!({ "v": 1, "id": DEAL, "kind": "dispute", "by": "a@example.com" })), "a@example.com").unwrap();
        assert_eq!(e.kind, Kind::Dispute);
        let o = object_of(DEAL, &Read { entry: e, person: "p@example.com".into(), ..read });
        assert_eq!((o.id.as_str(), o.value["kind"].clone(), o.grantor.as_deref()), ("ev_1", json!("dispute"), Some("p@example.com")));
        assert!(o.path.ends_with("/evidence/"));
    }

    #[test]
    fn a_write_outside_a_deal_or_at_anothers_place_is_refused_here() {
        assert!(entry_of(&spec("/providers/paymasters/pay@example.com/".into(), "listing", json!({})), "pay@example.com").is_err());
        assert!(entry_of(&spec(format!("/agreements/{DEAL}/other@example.com/"), "approved", json!({})), "pay@example.com").is_err());
        assert!(entry_of(&spec(format!("/agreements/{DEAL}/pay@example.com/"), "proposal", json!({})), "pay@example.com").is_err());
    }
}
