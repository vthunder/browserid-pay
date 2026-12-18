//! Reading the SBO database and submitting signed wire batches, both through
//! an sbo-daemon's `/v1/*` (always with `repo=`): the daemon holds the repo's
//! TurboDA credentials and refreshes issuer DNSSEC evidence ahead of any write
//! that needs it. Both behind traits so tests can fake them.

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use serde_json::Value;

/// A confirmed-or-pending object as the daemon serves it: we keep the
/// attributed author (`creator`), the payload (`value`), confirmation, and
/// where and when the record included it.
#[derive(Debug, Clone)]
pub struct ObjectView {
    pub path: String,
    pub id: String,
    pub creator: String,
    /// Whose grant the entry was written under, when that is not `creator`:
    /// the person an agent acted for, as the daemon verified it. `None` when
    /// the writer acted in its own name.
    pub grantor: Option<String>,
    pub value: Value,
    pub confirmed: bool,
    /// The object's place in the record's ORDER, `None` while it is still
    /// pending. Use it to sort entries and for nothing else: it is a block
    /// number today and need not be one tomorrow. Never do arithmetic on it.
    pub block: Option<u64>,
    /// The TIME the record gave this object when it included it (UNIX
    /// seconds), `None` while it is pending (it has not landed, so it has met
    /// no deadline). This is the only time on an entry that its writer did not
    /// choose, so it is what every deadline is compared with. A time inside a
    /// payload is the writer's claim about itself and nothing validates it
    /// (`browserid-pay-e1ou`, `browserid-pay-m0zt`).
    pub time: Option<i64>,
    /// The object's place among the writes in its block, `None` while it is
    /// pending (or from a daemon that does not serve it). With `block` it is
    /// the record's order: sort by [`ObjectView::order`], never by id.
    pub position: Option<u32>,
}

impl ObjectView {
    /// The record's order, for sorting: block, then place in the block, then
    /// (only for a daemon that does not serve the place) id. Pending entries
    /// come after every landed one.
    pub fn order(&self) -> (bool, Option<u64>, Option<u32>, String) {
        (self.block.is_none(), self.block, self.position, self.id.clone())
    }
}

impl ObjectView {
    /// The person behind this entry: whose grant it was written under, or the
    /// writer itself when it acted in its own name.
    pub fn person(&self) -> &str {
        self.grantor.as_deref().filter(|g| !g.is_empty()).unwrap_or(&self.creator)
    }
}

#[async_trait]
pub trait ChainReader: Send + Sync {
    async fn get_object(&self, path: &str, id: &str) -> Result<Option<ObjectView>>;
    async fn list_prefix(&self, prefix: &str) -> Result<Vec<ObjectView>>;
    /// The record's current time (UNIX seconds): the inclusion time of the
    /// newest entry-bearing position the daemon has processed. This is "now"
    /// for every deadline. A deadline has passed once this is past it: no
    /// entry still to come can be given an earlier time. Never use the
    /// service's own clock for that.
    ///
    /// Deliberately fallible and deliberately NOT defaulted: a caller that
    /// cannot read it must fail closed rather than guess.
    async fn now(&self) -> Result<i64>;
}

#[async_trait]
pub trait ChainWriter: Send + Sync {
    /// Submit one wire batch; returns a submission id.
    async fn submit(&self, wire: Vec<u8>) -> Result<String>;
}

pub struct DaemonReader {
    pub daemon: String,
    pub repo: String,
    http: reqwest::Client,
}

impl DaemonReader {
    pub fn new(daemon: &str, repo: &str) -> Self {
        Self {
            daemon: daemon.trim_end_matches('/').to_string(),
            repo: repo.to_string(),
            // A daemon that stops answering must not hold up whoever reads
            // through it (the paymaster's approve waited on one, 2026-12-17).
            http: reqwest::Client::builder()
                .no_proxy()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("http client"),
        }
    }
    fn view(v: &Value) -> Option<ObjectView> {
        Some(ObjectView {
            path: v["path"].as_str()?.to_string(),
            id: v["id"].as_str()?.to_string(),
            creator: v["creator"].as_str().unwrap_or("").to_string(),
            grantor: v["grantor"].as_str().filter(|g| !g.is_empty()).map(String::from),
            value: v.get("value").cloned().unwrap_or(Value::Null),
            confirmed: v["confirmed"].as_bool().unwrap_or(false),
            // A pending entry has no place in the order yet (the daemon
            // serves its head at submission there).
            block: if v["confirmed"].as_bool().unwrap_or(false) { v["block"].as_u64() } else { None },
            // A time is honoured only on a confirmed entry.
            time: if v["confirmed"].as_bool().unwrap_or(false) { v["time"].as_i64() } else { None },
            position: if v["confirmed"].as_bool().unwrap_or(false) { v["position"].as_u64().and_then(|p| u32::try_from(p).ok()) } else { None },
        })
    }
}

#[async_trait]
impl ChainReader for DaemonReader {
    async fn get_object(&self, path: &str, id: &str) -> Result<Option<ObjectView>> {
        let resp = self
            .http
            .get(format!("{}/v1/object", self.daemon))
            .query(&[("path", path), ("id", id), ("repo", &self.repo)])
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v: Value = resp.error_for_status()?.json().await?;
        Ok(Self::view(&v))
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<ObjectView>> {
        let v: Value = self
            .http
            .get(format!("{}/v1/list", self.daemon))
            .query(&[("prefix", prefix), ("repo", &self.repo)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let arr = v.as_array().or_else(|| v["objects"].as_array()).cloned().unwrap_or_default();
        Ok(arr.iter().filter_map(Self::view).collect())
    }

    async fn now(&self) -> Result<i64> {
        let v: Value = self
            .http
            .get(format!("{}/v1/head", self.daemon))
            .query(&[("repo", &self.repo)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        v["time"].as_i64().context("head: the daemon reports no record time")
    }
}

/// Submit through a daemon: `POST <daemon>/v1/submit?repo=<repo>` with the
/// raw wire. Returns the daemon's `submission_id`.
pub struct DaemonWriter {
    url: String,
    http: reqwest::Client,
}

impl DaemonWriter {
    pub fn new(daemon: &str, repo: &str) -> Self {
        Self::at_url(&format!("{}/v1/submit?repo={}", daemon.trim_end_matches('/'), crate::encode_repo(repo)))
    }
    /// An explicit submit URL (dev/demo stub daemons).
    pub fn at_url(url: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("http client");
        Self { url: url.to_string(), http }
    }
}

#[async_trait]
impl ChainWriter for DaemonWriter {
    async fn submit(&self, wire: Vec<u8>) -> Result<String> {
        let resp = self.http.post(&self.url).header("Content-Type", "application/octet-stream").body(wire).send().await?;
        if !resp.status().is_success() {
            bail!("submit to {} failed ({}): {}", self.url, resp.status(), resp.text().await.unwrap_or_default());
        }
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if let Some(refreshed) = v["evidence_refreshed"].as_array().filter(|a| !a.is_empty()) {
            tracing::info!(?refreshed, "daemon refreshed issuer evidence ahead of the write");
        }
        v["submission_id"].as_str().map(String::from).or_else(|| v["hash"].as_str().map(String::from)).context("daemon submit: no submission_id")
    }
}

/// Dev/test writer: logs and drops.
pub struct LogWriter;
#[async_trait]
impl ChainWriter for LogWriter {
    async fn submit(&self, wire: Vec<u8>) -> Result<String> {
        tracing::warn!(bytes = wire.len(), "no chain writer configured: write dropped");
        Ok("dropped".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A confirmed object carries its place in the order and the time the
    /// record gave it. That time is what deadlines are measured against
    /// (`browserid-pay-m0zt`) — never a timestamp in the payload.
    #[test]
    fn view_reads_the_order_and_the_time() {
        let v = json!({ "path": "/agreements/a/", "id": "proposal", "creator": "a@x.test",
                        "value": { "v": 1 }, "confirmed": true, "block": 3_885_219u64, "time": 1_765_000_000i64 });
        let o = DaemonReader::view(&v).expect("view");
        assert_eq!(o.block, Some(3_885_219));
        assert_eq!(o.time, Some(1_765_000_000));
        assert!(o.confirmed);
    }

    /// The daemon says whose grant an entry was written under; with none, the
    /// person behind the entry is the writer.
    #[test]
    fn view_reads_the_grantor_and_the_person_behind_an_entry() {
        let v = json!({ "path": "/agreements/a/x/", "id": "proposal", "creator": "a+agent@x.test", "grantor": "a@x.test",
                        "value": { "v": 1 }, "confirmed": true, "block": 1u64, "time": 1_765_000_000i64 });
        let o = DaemonReader::view(&v).expect("view");
        assert_eq!(o.grantor.as_deref(), Some("a@x.test"));
        assert_eq!(o.person(), "a@x.test");
        let own = json!({ "path": "/agreements/a/j/", "id": "ruling", "creator": "judge@dsp.test",
                          "value": { "v": 1 }, "confirmed": true, "block": 2u64, "time": 1_765_000_000i64 });
        let o = DaemonReader::view(&own).expect("view");
        assert_eq!(o.grantor, None);
        assert_eq!(o.person(), "judge@dsp.test");
    }

    /// A pending object has no block yet: it has not landed, so it has no
    /// place in chain order and cannot have met a deadline.
    #[test]
    fn pending_objects_have_no_block() {
        let v = json!({ "path": "/agreements/a/", "id": "delivery", "creator": "b@y.test",
                        "value": { "v": 1 }, "confirmed": false, "time": 1_765_000_000i64 });
        let o = DaemonReader::view(&v).expect("view");
        assert_eq!(o.block, None);
        assert_eq!(o.time, None, "a pending entry has no time, whatever the daemon says");
        assert!(!o.confirmed);
    }

    /// A credential issued for one ledger must not be treated as usable on
    /// another. The two failure modes are very different: an unwarranted
    /// audience surfaces as "no matching grant" at write time, long after
    /// startup reported healthy, which is how a repoint turns into a silent
    /// outage (browserid-pay-4v59).
    #[tokio::test]
    async fn a_credential_knows_which_ledgers_it_is_warranted_for() {
        let id = crate::identity::Identity::new(std::path::PathBuf::from("/nonexistent/identity.json"));
        // Nothing loaded: no audience is warranted, so a caller must provision.
        assert!(!id.has_audience("sbo+raw://avail:turing:506/").await);
        id.state.lock().await.audiences = vec!["sbo+raw://avail:turing:530/".into()];
        assert!(id.has_audience("sbo+raw://avail:turing:530/").await);
        assert!(
            !id.has_audience("sbo+raw://avail:turing:506/").await,
            "a 530 credential must not pass as a 506 one"
        );
    }

    /// A daemon that returns a block we cannot parse must not silently become
    /// "pending" — but it also must not panic. `None` is the safe reading, and
    /// callers fail closed on it.
    #[test]
    fn a_malformed_block_reads_as_absent() {
        let v = json!({ "path": "/x/", "id": "y", "creator": "", "value": null,
                        "confirmed": true, "block": "not-a-number" });
        assert_eq!(DaemonReader::view(&v).expect("view").block, None);
    }
}
