//! Bundle verification: the paymaster is a relying party for its own origin.
//!
//! Production verifies the conformant way (DNSSEC-resolved issuer keys,
//! fail-closed status checks). Dev mode pins issuer keys and skips status —
//! never in production.

use crate::config::Config;
use anyhow::{anyhow, Result};
use browserid_core::chain::ChainPresentation;
use browserid_core::device::ScopeEntry;
use browserid_core::PublicKey;
use browserid_rp::{VerifiedIdentity, Verifier};

pub struct Verify {
    verifier: Verifier,
    dns: Option<browserid_dnssec::DnsFetcher>,
}

/// What a verified presentation tells the paymaster. It may be four objects
/// (a grant presented by its grantee) or a managed agent's seven
/// (`identity.manager` is then set, `identity.email` is the owner and
/// `identity.grantee` the agent).
pub struct Verified {
    pub identity: VerifiedIdentity,
    /// The scope entries that bind the caller, parameters included: the
    /// warrant's, or with a chain the agent record's (the innermost record,
    /// never the manager grant's).
    pub scopes: Vec<ScopeEntry>,
    /// When the root grant was issued and when it ends: the warrant, or with
    /// a chain the manager grant. `identity.warrant_status` names the same
    /// object.
    pub iat: i64,
    pub exp: i64,
}

impl Verify {
    /// A verifier for this paymaster's origin, the only audience it accepts.
    pub fn new(cfg: &Config) -> Result<Self> {
        let mut v = Verifier::new(cfg.origin.clone());
        for d in &cfg.accepted_fallbacks {
            v = v.accept_fallback(d.clone());
        }
        let dns = if cfg.dev {
            v = v.without_status_checks().allow_private_status_hosts();
            for (domain, key) in &cfg.trust_issuers {
                let pk = PublicKey::parse(key)
                    .map_err(|e| anyhow!("PAY_TRUST_ISSUER {domain}: {e}"))?;
                v = v.trust_issuer(domain.clone(), pk);
            }
            None
        } else {
            anyhow::ensure!(
                cfg.trust_issuers.is_empty(),
                "PAY_TRUST_ISSUER is dev-only (set PAY_DEV=1)"
            );
            Some(browserid_dnssec::DnsFetcher::new().map_err(|e| anyhow!(e))?)
        };
        Ok(Self { verifier: v, dns })
    }

    pub async fn presentation(&self, presentation: &str) -> Result<Verified, String> {
        let identity = match &self.dns {
            Some(dns) => self.verifier.verify_dnssec(presentation, dns).await,
            None => self.verifier.verify(presentation),
        }
        .map_err(|e| e.to_string())?;
        // The scopes are the verifier's: the innermost record's, verbatim.
        // The root grant's dates are not in the RP view, so the bundle
        // (already verified above) is read again, by type.
        let pres = ChainPresentation::parse(presentation).map_err(|e| e.to_string())?;
        let root = pres.warrant.claims();
        Ok(Verified {
            scopes: identity.scope_entries.clone(),
            identity,
            iat: root.iat,
            exp: root.exp,
        })
    }
}
