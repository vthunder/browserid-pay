//! Who is calling, read from a verified presentation for this origin.
//!
//! A person's grant to their manager is an ordinary warrant: grantor = the
//! person, grantee = the manager, audience = this paymaster's origin. Its
//! scopes are `pay:charge` with a `cap` (the backstop ceiling), `pay:read` and
//! `pay:fund` (agreement-v2). `pay:setup` and `pay:commit` are retired: they
//! still make the grantor the account, so nothing reads them as a sign-in,
//! but no route accepts them. The account is then the grantor. A service that is paid in its own name (an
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
pub const CHARGE_SCOPE: &str = "pay:charge";
pub const READ_SCOPE: &str = "pay:read";
pub const FUND_SCOPE: &str = "pay:fund";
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

/// The ceiling a capped scope (`pay:charge`, or v1's `pay:commit`) carries.
#[derive(Debug, Clone)]
pub struct Ceiling {
    pub cap_minor: i64,
    pub currency: String,
    /// The window as the grant wrote it (an ISO 8601 duration), if any.
    pub window: Option<String>,
    pub period: Period,
    /// The grant named no amount: this is the paymaster's own backstop
    /// (`internal_cap_minor`), counted by calendar month.
    pub internal: bool,
}

/// The most a person's manager may charge in a calendar month under a
/// `pay:charge` that names no amount (`PAY_CHARGE_CAP`, default 200.00). The
/// manager keeps the person's own limits; this is the backstop should it
/// fail or be breached.
pub fn internal_cap_minor() -> i64 {
    static CAP: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| crate::config::money_minor(&std::env::var("PAY_CHARGE_CAP").unwrap_or_else(|_| "200.00".into()), 20_000))
}

/// How a ceiling's window repeats, counted from the pair's first commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// No window: one count for ever.
    Forever,
    /// A fixed length (`P30D`, `PT12H`).
    Secs(i64),
    /// Whole calendar months (`P1M`, `P3M`, `P1Y`): it starts again on the
    /// same day of the month and time of day as the first commit, or on the
    /// last day of a month too short to have that day.
    Months(u32),
}

impl Period {
    /// Read a cap's window. A window written only in years and months is a
    /// calendar period; anything else is its length in seconds.
    pub fn of(window: Option<&str>, secs: Option<i64>) -> Period {
        match (window.and_then(calendar_months), secs) {
            (Some(m), _) => Period::Months(m),
            (None, Some(s)) if s > 0 => Period::Secs(s),
            _ => Period::Forever,
        }
    }

    /// The window `now` falls in, counted from `first`: its start, and when
    /// the next one starts (`None` when there is no window). Before `first`
    /// the answer is the first window.
    pub fn around(&self, first: i64, now: i64) -> (i64, Option<i64>) {
        match *self {
            Period::Forever => (first, None),
            Period::Secs(w) => {
                let from = crate::db::window_start(first, Some(w), now);
                (from, Some(from + w))
            }
            Period::Months(n) => {
                // Every boundary is counted from the first commit, so a
                // short month never shifts the ones after it.
                let at = |k: u32| {
                    chrono::DateTime::from_timestamp(first, 0)
                        .and_then(|d| d.checked_add_months(chrono::Months::new(k.checked_mul(n)?)))
                        .map(|d| d.timestamp())
                };
                let mut k = 0u32;
                loop {
                    match at(k + 1) {
                        Some(next) if next <= now && k < 12_000 => k += 1,
                        next => return (at(k).unwrap_or(first), next),
                    }
                }
            }
        }
    }
}

/// `P1M` → 1, `P1Y` → 12, `P1Y6M` → 18. `None` for anything with weeks,
/// days or a time part, and for zero.
fn calendar_months(w: &str) -> Option<u32> {
    let rest = w.strip_prefix('P')?;
    let (years, rest) = match rest.split_once('Y') {
        Some((y, r)) => (y.parse::<u32>().ok()?, r),
        None => (0, rest),
    };
    let months = match rest.strip_suffix('M') {
        Some(m) => m.parse::<u32>().ok()?,
        None if rest.is_empty() => 0,
        None => return None,
    };
    let total = years.checked_mul(12)?.checked_add(months)?;
    (total > 0).then_some(total)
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

    /// The ceiling on the presented `scope` (`pay:charge`). `Ok(None)` when
    /// the grant has no such scope; an error when it has one this paymaster
    /// will not honour (no cap, or a cap it cannot read). An uncapped budget
    /// is never what a consent screen said.
    pub fn ceiling(&self, scope: &str) -> Result<Option<Ceiling>, String> {
        for e in &self.scopes {
            match e {
                ScopeEntry::Bare(s) if s == scope => return Err(format!("{scope} without a cap")),
                ScopeEntry::Parameterized(p) if p.scope == scope => {
                    let cap = p.cap.as_ref().ok_or_else(|| format!("{scope} without a cap"))?;
                    let cap_minor = cap.amount_minor().ok_or("malformed cap amount")? as i64;
                    let window_secs = cap.window_secs().map_err(|_| "malformed cap window")?.map(|w| w as i64);
                    return Ok(Some(Ceiling { cap_minor, currency: cap.currency.clone(), window: cap.window.clone(), period: Period::of(cap.window.as_deref(), window_secs), internal: false }));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// The ceiling on `pay:charge`: the grant's cap, or, when the grant
    /// names no amount, this paymaster's internal cap per calendar month in
    /// `currency`. `Ok(None)` when the grant has no `pay:charge`.
    pub fn charge_ceiling(&self, currency: &str) -> Result<Option<Ceiling>, String> {
        for e in &self.scopes {
            let uncapped = match e {
                ScopeEntry::Bare(s) => s == CHARGE_SCOPE,
                ScopeEntry::Parameterized(p) => p.scope == CHARGE_SCOPE && p.cap.is_none(),
            };
            if uncapped {
                return Ok(Some(Ceiling {
                    cap_minor: internal_cap_minor(),
                    currency: currency.to_string(),
                    window: Some("P1M".into()),
                    period: Period::Months(1),
                    internal: true,
                }));
            }
        }
        self.ceiling(CHARGE_SCOPE)
    }
}

/// Verify a presentation for this paymaster's origin.
pub async fn caller(verify: &Verify, presentation: &str) -> Result<Caller, String> {
    let v = verify.presentation(presentation).await?;
    match v.identity.manager {
        None => Ok(resolve(v.identity.email, v.identity.grantee, v.scopes)),
        Some(_) => resolve_managed(v.identity.grantee, v.scopes),
    }
}

/// Decide whose account a managed agent's presentation (seven objects) speaks
/// for: only ever the agent's own, and only when its agent record carries
/// `login`, as for any other delegated presentation. The owner's account is
/// reached through the manager, on the owner's own `pay:` grant to it: a
/// chain that carries a `pay:` scope is refused outright.
pub fn resolve_managed(agent: String, scopes: Vec<ScopeEntry>) -> Result<Caller, String> {
    if let Some(s) = scopes.iter().find(|e| e.scope().starts_with("pay:")) {
        return Err(format!(
            "a managed agent's presentation carries '{}': an owner's account is reached only through their manager",
            s.scope()
        ));
    }
    let mut c = Caller { account: agent.clone(), actor: agent, scopes, itself: false };
    c.itself = c.has(LOGIN_SCOPE);
    Ok(c)
}

/// Decide whose account a verified presentation speaks for.
pub fn resolve(grantor: String, grantee: String, scopes: Vec<ScopeEntry>) -> Caller {
    let mut c = Caller { account: grantor.clone(), actor: grantee.clone(), scopes, itself: false };
    let for_grantor = [SETUP_SCOPE, COMMIT_SCOPE, CHARGE_SCOPE, READ_SCOPE, FUND_SCOPE].iter().any(|s| c.has(s));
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
        // (see also `calendar_periods` below)
        // A grant with neither is nobody's account here.
        let c = resolve("dan@x.test".into(), "bot@x.test".into(), vec![bare("other")]);
        assert!(!c.is_itself() && !c.has(SETUP_SCOPE));
    }

    #[test]
    fn a_managed_agent_speaks_only_for_its_own_account() {
        // Signing in: its own account, as for a delegated four-object grant.
        let c = resolve_managed("dan+agent@x.test".into(), vec![bare(LOGIN_SCOPE)]).unwrap();
        assert_eq!((c.account.as_str(), c.actor.as_str(), c.is_itself()), ("dan+agent@x.test", "dan+agent@x.test", true));
        // Without `login`: nobody's account, and never the owner's.
        let c = resolve_managed("dan+agent@x.test".into(), vec![bare("other")]).unwrap();
        assert_eq!((c.account.as_str(), c.is_itself()), ("dan+agent@x.test", false));
        // A `pay:` scope passed down a chain is refused, with or without `login`.
        for scopes in [vec![bare(SETUP_SCOPE)], vec![bare(LOGIN_SCOPE), bare(COMMIT_SCOPE)], vec![bare("pay:transfer")]] {
            assert!(resolve_managed("dan+agent@x.test".into(), scopes).is_err());
        }
    }

    fn ts(s: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
    }

    #[test]
    fn calendar_periods() {
        assert_eq!(Period::of(Some("P1M"), Some(30 * 86_400)), Period::Months(1));
        assert_eq!(Period::of(Some("P1Y6M"), Some(1)), Period::Months(18));
        assert_eq!(Period::of(Some("P30D"), Some(30 * 86_400)), Period::Secs(30 * 86_400));
        assert_eq!(Period::of(Some("P1M2D"), Some(32 * 86_400)), Period::Secs(32 * 86_400));
        assert_eq!(Period::of(Some("PT1M"), Some(60)), Period::Secs(60), "a minute is not a month");
        assert_eq!(Period::of(None, None), Period::Forever);

        // First commit 20 October 09:12: it counts again on 20 November at
        // 09:12, not 30 days later.
        let first = ts("2026-10-20T09:12:00Z");
        let m = Period::Months(1);
        assert_eq!(m.around(first, first), (first, Some(ts("2026-11-20T09:12:00Z"))));
        assert_eq!(m.around(first, ts("2026-11-20T09:11:59Z")).0, first);
        assert_eq!(m.around(first, ts("2026-11-20T09:12:00Z")), (ts("2026-11-20T09:12:00Z"), Some(ts("2026-12-20T09:12:00Z"))));
        assert_eq!(m.around(first, ts("2027-03-01T00:00:00Z")).0, ts("2027-02-20T09:12:00Z"));

        // A first commit on the 31st: short months end on their last day,
        // and the months after go back to the 31st.
        let first = ts("2027-01-31T10:00:00Z");
        assert_eq!(m.around(first, ts("2027-02-10T00:00:00Z")), (first, Some(ts("2027-02-28T10:00:00Z"))));
        assert_eq!(m.around(first, ts("2027-03-05T00:00:00Z")), (ts("2027-02-28T10:00:00Z"), Some(ts("2027-03-31T10:00:00Z"))));

        assert_eq!(Period::Secs(100).around(1000, 1250), (1200, Some(1300)));
        assert_eq!(Period::Forever.around(1000, 99_999), (1000, None));
    }
}
