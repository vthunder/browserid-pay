//! Who is calling, read from a verified presentation for this origin.
//!
//! A person's grant to their manager is an ordinary warrant: grantor = the
//! person, grantee = the manager, audience = this paymaster's origin. Its
//! scopes are `pay:setup` and `pay:commit` with a `cap` (the ceiling). The
//! account is then the grantor. A service that is paid in its own name (an
//! adjudicator, a contribution recipient) signs in as itself: a presentation
//! with no `pay:` scope whose grant is its own, or one carrying `login` (a
//! service provisioned at a broker holds grants its operator approved, so the
//! grantor is the operator; `login` lets the grantee act as itself and gives
//! no reach into the grantor's account).

use crate::verify::Verify;
use browserid_core::device::ScopeEntry;
use serde::Serialize;

pub const SETUP_SCOPE: &str = "pay:setup";
pub const COMMIT_SCOPE: &str = "pay:commit";
pub const LOGIN_SCOPE: &str = "login";

/// A refusal: `{ error, detail }`. The code is the contract; the detail is
/// for a person reading a log.
#[derive(Debug, Serialize)]
pub struct Refusal {
    pub error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

pub fn refuse(error: &'static str, detail: impl Into<String>) -> Refusal {
    Refusal { error, detail: Some(detail.into()) }
}

/// The ceiling a `pay:commit` scope carries.
#[derive(Debug, Clone)]
pub struct Ceiling {
    pub cap_minor: i64,
    pub currency: String,
    /// The window as the grant wrote it (an ISO 8601 duration), if any.
    pub window: Option<String>,
    pub window_secs: Option<i64>,
}

pub struct Caller {
    /// Whose account this is: the grantor under a `pay:` scope, the acting
    /// identity when it is signed in as itself.
    pub account: String,
    itself: bool,
    /// The grantee: who is acting (the manager, or the account itself).
    pub actor: String,
    pub scopes: Vec<ScopeEntry>,
}

impl Caller {
    /// Signed in as itself: the account is the acting identity's own.
    pub fn is_itself(&self) -> bool {
        self.itself
    }

    pub fn has(&self, scope: &str) -> bool {
        self.scopes.iter().any(|e| match e {
            ScopeEntry::Bare(s) => s == scope,
            ScopeEntry::Parameterized(p) => p.scope == scope,
        })
    }

    /// The ceiling on the presented `pay:commit` scope. `Ok(None)` when the
    /// grant has no such scope; an error when it has one this paymaster will
    /// not honour (no cap, or a cap it cannot read). An uncapped budget is
    /// never what a consent screen said.
    pub fn ceiling(&self) -> Result<Option<Ceiling>, String> {
        for e in &self.scopes {
            match e {
                ScopeEntry::Bare(s) if s == COMMIT_SCOPE => return Err("pay:commit without a cap".into()),
                ScopeEntry::Parameterized(p) if p.scope == COMMIT_SCOPE => {
                    let cap = p.cap.as_ref().ok_or("pay:commit without a cap")?;
                    let cap_minor = cap.amount_minor().ok_or("malformed cap amount")? as i64;
                    let window_secs = cap.window_secs().map_err(|_| "malformed cap window")?.map(|w| w as i64);
                    return Ok(Some(Ceiling { cap_minor, currency: cap.currency.clone(), window: cap.window.clone(), window_secs }));
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

/// Verify a presentation for this paymaster's origin.
pub async fn caller(verify: &Verify, presentation: &str) -> Result<Caller, String> {
    let v = verify.presentation(presentation).await?;
    Ok(resolve(v.identity.email, v.identity.grantee, v.scopes))
}

/// Decide whose account a verified presentation speaks for.
pub fn resolve(grantor: String, grantee: String, scopes: Vec<ScopeEntry>) -> Caller {
    let mut c = Caller { account: grantor.clone(), actor: grantee.clone(), scopes, itself: false };
    let for_grantor = c.has(SETUP_SCOPE) || c.has(COMMIT_SCOPE);
    if !for_grantor && (grantor == grantee || c.has(LOGIN_SCOPE)) {
        c.account = grantee;
        c.itself = true;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(s: &str) -> ScopeEntry { ScopeEntry::Bare(s.into()) }

    #[test]
    fn whose_account_a_presentation_speaks_for() {
        // A person's grant to a manager: the person's account.
        let c = resolve("dan@x.test".into(), "manager@d.test".into(), vec![bare(SETUP_SCOPE)]);
        assert_eq!((c.account.as_str(), c.is_itself()), ("dan@x.test", false));
        // A service whose own grant it is.
        let c = resolve("judge@d.test".into(), "judge@d.test".into(), vec![]);
        assert_eq!((c.account.as_str(), c.is_itself()), ("judge@d.test", true));
        // A service provisioned by its operator, signing in: its own account,
        // never the operator's.
        let c = resolve("op@d.test".into(), "judge@d.test".into(), vec![bare(LOGIN_SCOPE)]);
        assert_eq!((c.account.as_str(), c.is_itself()), ("judge@d.test", true));
        // `login` beside a `pay:` scope does not turn the grantor's account
        // into the grantee's, or the reverse.
        let c = resolve("dan@x.test".into(), "manager@d.test".into(), vec![bare(LOGIN_SCOPE), bare(SETUP_SCOPE)]);
        assert_eq!((c.account.as_str(), c.is_itself()), ("dan@x.test", false));
        // A grant with neither is nobody's account here.
        let c = resolve("dan@x.test".into(), "bot@x.test".into(), vec![bare("other")]);
        assert!(!c.is_itself() && !c.has(SETUP_SCOPE));
    }
}
