//! The paymaster on the record: its own delegated identity (provisioned once,
//! like the judge), its provider listing, and the `Publisher` that posts its
//! entries (`approved`, `paid`, …; v1's `committed` and `settled`) and its
//! attestations through the daemon.

use crate::config::Config;
use crate::agreements::Publisher;
use chain::{ChainWriter, Identity, ProvisionSpec, WriteSpec};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct ChainPublisher {
    pub identity: Arc<Identity>,
    pub writer: Arc<dyn ChainWriter>,
    pub chain_audience: String,
}

impl ChainPublisher {
    async fn post(&self, spec: WriteSpec, what: &str) {
        let wire = match self.identity.sign_write(&self.chain_audience, &spec).await {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("{what}: not posted (identity not provisioned?): {e:#}");
                return;
            }
        };
        match self.writer.submit(wire).await {
            Ok(sub) => tracing::info!(%sub, "{what} posted"),
            Err(e) => tracing::error!("{what}: submit failed: {e:#}"),
        }
    }

    async fn attest(&self, subject: &str, kind: &str, value: Value) {
        // The Dulybound record keeps deals only: a reputation there is
        // worked out from the deals' own entries.
        if chain::is_record(&self.chain_audience) {
            return;
        }
        let Some(me) = self.identity.email().await else { return };
        let payload = json!({
            "subject": subject, "type": kind, "value": value,
            "issued_at": chrono::Utc::now().timestamp(), "expires": null, "issuer": me,
        });
        self.post(
            WriteSpec {
                // `/u/<issuer>/…`: one user-namespace convention on the shared
                // chain (browserid-pay-4v59). The Owner header is already set by
                // `sign_write`, which is what `/u/$owner/**` matches on — an
                // absent Owner would leave the pattern unsubstituted and fail
                // closed.
                path: format!("/u/{me}/attestations/{subject}/"),
                id: kind.into(),
                schema: "attestation.v1".into(),
                payload: serde_json::to_vec(&payload).expect("attestation json"),
            },
            &format!("attestation {kind} on {subject}"),
        )
        .await;
    }
}

impl ChainPublisher {
    /// One entry under the paymaster's own place in an agreement, where a
    /// reader that knows the agreement's paymaster looks for it.
    async fn post_entry(&self, id: &str, entry: &str, schema: &str, payload: Value) {
        let Some(me) = self.identity.email().await else {
            tracing::warn!("{entry} for {id}: not posted (identity not provisioned)");
            return;
        };
        self.post(
            WriteSpec {
                path: chain::agreement::writer_path(id, &me),
                id: entry.into(),
                schema: schema.into(),
                payload: serde_json::to_vec(&payload).expect("entry json"),
            },
            &format!("{entry} for {id}"),
        )
        .await;
    }
}

#[async_trait::async_trait]
impl Publisher for ChainPublisher {
    async fn committed(&self, id: &str) {
        // No amount and no accounts: it says the paymaster holds the total
        // the agreed terms imply. Who each agent acts for is on the parties'
        // own entries.
        self.post_entry(id, "committed", "agreement.committed.v1", json!({ "v": 1, "id": id })).await;
    }

    async fn settled(&self, id: &str, outcome: &str) {
        self.post_entry(id, "settled", "agreement.settled.v1", json!({ "v": 1, "id": id, "outcome": outcome })).await;
    }

    async fn adjudicator_replaced(&self, id: &str, from: &str, to: &str) {
        let payload = json!({ "v": 1, "id": id, "from": from, "to": to, "at": chrono::Utc::now().timestamp() });
        self.post_entry(id, "adjudicator", "agreement.adjudicator.v1", payload).await;
    }

    async fn entry(&self, id: &str, entry: &str, payload: Value) {
        // agreement-v2 keeps the v1 schema names; the payload says `v: 2`.
        self.post_entry(id, entry, &format!("agreement.{entry}.v1"), payload).await;
    }

    async fn attest(&self, subject: &str, kind: &str, value: Value) {
        // The Dulybound record keeps deals only: a reputation there is
        // worked out from the deals' own entries.
        if chain::is_record(&self.chain_audience) {
            return;
        }
        ChainPublisher::attest(self, subject, kind, value).await;
    }

    async fn attest_settled(&self, contract_id: &str, parties: (&str, &str), outcome: &str, price_minor: i64, currency: &str) {
        // A ruling-driven settlement is a dispute in the reputation record.
        let kind = if outcome.starts_with("ruled:") { "agreement:disputed" } else { "agreement:settled" };
        let band = value_band(price_minor);
        for (p, role) in [(parties.0, "payer"), (parties.1, "payee")] {
            self.attest(
                p,
                kind,
                json!({ "contract": contract_id, "outcome": outcome, "role": role, "value_band": band, "currency": currency }),
            )
            .await;
        }
    }
}

/// The price as a band, never the amount (reputation draft: "value bands
/// only"). Bands are in major units of the deployment currency.
pub fn value_band(price_minor: i64) -> &'static str {
    let major = price_minor / 100;
    match major {
        m if m < 10 => "lt10",
        m if m < 100 => "10-100",
        m if m < 1_000 => "100-1k",
        m if m < 10_000 => "1k-10k",
        _ => "gte10k",
    }
}

#[cfg(test)]
mod tests {
    use super::value_band;
    #[test]
    fn value_bands() {
        assert_eq!(value_band(999), "lt10");
        assert_eq!(value_band(1_000), "10-100");
        assert_eq!(value_band(5_600), "10-100");
        assert_eq!(value_band(10_000), "100-1k");
        assert_eq!(value_band(99_999), "100-1k");
        assert_eq!(value_band(100_000), "1k-10k");
        assert_eq!(value_band(1_000_000), "gte10k");
    }
}

/// What the paymaster asks the approver for: its own delegated identity
/// (handle `paymaster`) and a chain warrant for its agreement entries, its
/// listing and settlement attestations.
pub fn provision_spec(cfg: &Config) -> ProvisionSpec {
    ProvisionSpec {
        handle: cfg.handle.clone(),
        label: "browserid-pay paymaster".into(),
        message: "The paymaster for browserid-pay agreements: it posts what it has approved, charged and settled, and settlement attestations, to the dsp.fyi database. Name it and pick which of your identities delegates; it acts as its own identity, attributed to you.".into(),
        grants: vec![browserid_agent::GrantRequest {
            audience: cfg.chain_audience.clone(),
            scopes: chain::record::scopes(&cfg.chain_audience, &["action:post", "path:/agreements/**", "path:/providers/paymasters/**", "path:/u/*/attestations/**"]),
        }],
    }
}

/// The paymaster's listing: what it posts at
/// `/providers/paymasters/<identity>/listing` and serves at
/// `/.well-known/paymaster`. A client uses the paymaster only when the two
/// agree on `identity` and `origin`. `sealing_key` is the one current key an
/// adjudicator seals this paymaster's copy of a ruling to. `holds` is there
/// only when it places holds.
pub fn listing(cfg: &Config, me: &str, seal: &chain::seal::SealKey) -> Value {
    let mut v = json!({
        "v": 1,
        "identity": me,
        "name": cfg.name,
        "origin": cfg.origin,
        "fee": { "amount": cfg.fee, "currency": cfg.currency },
        "currencies": [cfg.currency],
        "ruling_window_secs": cfg.ruling_window_secs,
        "sealing_key": seal.public_b64(),
        "sealing_scheme": chain::seal::SCHEME,
        "conformance": "browserid-pay-paymaster-v3",
        "card_fee": { "fixed": cfg.card_fee_fixed, "bps": cfg.card_fee_bps },
        "deal_limit": { "base": cfg.deal_limit_base },
        "test_credit": cfg.test_credit,
    });
    if cfg.hold_secs > 0 {
        v["holds"] = json!({ "secs": cfg.hold_secs });
    }
    v
}
