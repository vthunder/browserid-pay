//! Bundle verification: the paymaster is a relying party for its own origin.
//!
//! Production verifies the conformant way (DNSSEC-resolved issuer keys,
//! fail-closed status checks). Dev mode pins issuer keys and skips status —
//! never in production.

use crate::config::Config;
use anyhow::{anyhow, Result};
use browserid_core::device::{AccessPresentation, ScopeEntry};
use browserid_core::PublicKey;
use browserid_rp::{VerifiedIdentity, Verifier};

pub struct Verify {
    verifier: Verifier,
    dns: Option<browserid_dnssec::DnsFetcher>,
}

/// What a verified presentation tells the paymaster.
pub struct Verified {
    pub identity: VerifiedIdentity,
    /// The warrant's scope entries, parameters included.
    pub scopes: Vec<ScopeEntry>,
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
        // The RP view projects scopes to strings; the parameters live on the
        // warrant itself. Re-parse (already verified above) to read them.
        let pres = AccessPresentation::parse(presentation).map_err(|e| e.to_string())?;
        let claims = pres.warrant.claims();
        Ok(Verified {
            identity,
            scopes: claims.scopes.clone(),
            iat: claims.iat,
            exp: claims.exp,
        })
    }
}
