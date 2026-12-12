//! Bundle verification: the relay is a relying party for its own origin
//! (DNSSEC path in production, pinned issuers in dev). Same shape as the
//! paymaster's verifier.

use crate::config::Config;
use anyhow::{anyhow, Result};
use browserid_core::PublicKey;
use browserid_rp::{VerifiedIdentity, Verifier};

pub struct Verify {
    verifier: Verifier,
    dns: Option<browserid_dnssec::DnsFetcher>,
}

/// The acting identity (grantee) and the scope strings that bind it: the
/// warrant's, or for a managed agent (seven objects) the agent record's. The
/// agent is then the grantee, its owner the grantor, and the manager neither.
pub struct Verified {
    pub grantee: String,
    #[allow(dead_code)]
    pub grantor: String,
    pub scopes: Vec<String>,
}

impl Verify {
    pub fn new(cfg: &Config) -> Result<Self> {
        let mut v = Verifier::new(cfg.origin.clone());
        for d in &cfg.accepted_fallbacks {
            v = v.accept_fallback(d.clone());
        }
        let dns = if cfg.dev {
            v = v.without_status_checks().allow_private_status_hosts();
            for (domain, key) in &cfg.trust_issuers {
                let pk = PublicKey::parse(key).map_err(|e| anyhow!("RELAY_TRUST_ISSUER {domain}: {e}"))?;
                v = v.trust_issuer(domain.clone(), pk);
            }
            None
        } else {
            anyhow::ensure!(cfg.trust_issuers.is_empty(), "RELAY_TRUST_ISSUER is dev-only (set RELAY_DEV=1)");
            Some(browserid_dnssec::DnsFetcher::new().map_err(|e| anyhow!(e))?)
        };
        Ok(Self { verifier: v, dns })
    }

    pub async fn presentation(&self, presentation: &str) -> Result<Verified, String> {
        let id: VerifiedIdentity = match &self.dns {
            Some(dns) => self.verifier.verify_dnssec(presentation, dns).await,
            None => self.verifier.verify(presentation),
        }
        .map_err(|e| e.to_string())?;
        Ok(Verified { grantee: id.grantee, grantor: id.email, scopes: id.scopes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browserid_core::chain::{AgentRecord, AgentRegistration, ChainLink, ChainPresentation, MANAGE_AGENTS};
    use browserid_core::device::{AccessCert, Binding, DeviceCert, Holder, HolderMatcher, Purpose, ScopeEntry, Warrant};
    use browserid_core::{Assertion, KeyPair, StatusRef};
    use chrono::Duration;

    const ORIGIN: &str = "https://relay.test";
    const ISSUER: &str = "idp.test";
    const OWNER: &str = "alice@x.test";
    const MANAGER: &str = "manager@m.test";
    const AGENT: &str = "alice+agent@x.test";

    fn verify(issuer: &KeyPair) -> Verify {
        Verify::new(&Config {
            port: 0, origin: ORIGIN.into(), database_path: ":memory:".into(), accepted_fallbacks: vec![ISSUER.into()],
            dev: true, trust_issuers: vec![(ISSUER.into(), issuer.public_key().to_typed())],
        })
        .unwrap()
    }

    fn bare(s: &str) -> ScopeEntry { ScopeEntry::Bare(s.into()) }
    fn status(idx: u64) -> StatusRef { StatusRef { uri: "https://idp.test/status".into(), idx } }
    fn config_cert(issuer: &KeyPair, kp: &KeyPair, holder: &str, who: &str) -> DeviceCert {
        DeviceCert::create(ISSUER, &kp.public_key(), Purpose::Authorization, Holder::new(holder).unwrap(), vec![who.to_string()], Duration::days(90), issuer, None).unwrap()
    }

    /// A managed agent's seven objects for `audience`: the owner's grant to
    /// the manager carries `manage:agents` and `granted`; the agent record
    /// passes `passed` on.
    fn chained(issuer: &KeyPair, audience: &str, granted: &[&str], passed: &[&str]) -> ChainPresentation {
        let (access_kp, owner_kp, manager_kp) = (KeyPair::generate(), KeyPair::generate(), KeyPair::generate());
        let mut scopes = vec![bare(MANAGE_AGENTS)];
        scopes.extend(granted.iter().map(|s| bare(s)));
        let warrant = Warrant::create_v2(OWNER, MANAGER, Binding::Holder { matcher: HolderMatcher::new("br.manager").unwrap() }, audience, scopes, Duration::days(30), &owner_kp, status(1)).unwrap();
        let registration = AgentRegistration::create(ISSUER, OWNER, MANAGER, AGENT, status(2), issuer).unwrap();
        let record = AgentRecord::create(&warrant, &registration, HolderMatcher::new("ag.k1").unwrap(), passed.iter().map(|s| bare(s)).collect(), Duration::hours(24), &manager_kp).unwrap();
        ChainPresentation {
            access_cert: AccessCert::create(ISSUER, AGENT, Holder::new("ag.k1").unwrap(), &access_kp.public_key(), Duration::hours(1), issuer, None).unwrap(),
            assertion: Assertion::create(audience, Duration::minutes(5), &access_kp).unwrap(),
            links: vec![ChainLink { record, config_cert: config_cert(issuer, &manager_kp, "br.manager", MANAGER), registration }],
            warrant,
            config_cert: config_cert(issuer, &owner_kp, "br.main", OWNER),
        }
    }

    #[tokio::test]
    async fn a_managed_agent_is_admitted_as_itself_on_its_chain() {
        let issuer = KeyPair::generate();
        let v = verify(&issuer);
        let got = v.presentation(&chained(&issuer, ORIGIN, &["message"], &["message"]).encode()).await.unwrap();
        // The mailbox is the agent's: not its owner's, and not the manager's.
        assert_eq!((got.grantee.as_str(), got.grantor.as_str()), (AGENT, OWNER));
        assert_eq!(got.scopes, vec!["message".to_string()]);
    }

    #[tokio::test]
    async fn the_scopes_are_the_agent_records_not_the_manager_grants() {
        let issuer = KeyPair::generate();
        let v = verify(&issuer);
        // The manager holds `message` but passed on only `other`: the agent
        // has no `message` scope here, and never `manage:agents`.
        let got = v.presentation(&chained(&issuer, ORIGIN, &["message", "other"], &["other"]).encode()).await.unwrap();
        assert_eq!(got.scopes, vec!["other".to_string()]);
        // A chain for another audience is refused.
        assert!(v.presentation(&chained(&issuer, "https://elsewhere.test", &["message"], &["message"]).encode()).await.is_err());
        // The manager's own four objects are the manager, as before.
        let c = chained(&issuer, ORIGIN, &["message"], &["message"]);
        let manager_kp = KeyPair::generate();
        let four = format!(
            "{}~{}~{}~{}",
            AccessCert::create(ISSUER, MANAGER, Holder::new("br.manager").unwrap(), &manager_kp.public_key(), Duration::hours(1), &issuer, None).unwrap().encoded(),
            Assertion::create(ORIGIN, Duration::minutes(5), &manager_kp).unwrap().encoded(),
            c.warrant.encoded(),
            c.config_cert.encoded(),
        );
        assert_eq!(v.presentation(&four).await.unwrap().grantee, MANAGER);
    }
}
