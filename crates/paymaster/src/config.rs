//! Process configuration, from the environment (dokku `config:set`).

use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    /// Listen port.
    pub port: u16,
    /// Public origin — the audience every warrant and assertion must name.
    pub origin: String,
    /// SQLite path.
    pub database_path: String,
    /// Bearer token for the admin API (test credit). Empty disables it.
    pub admin_token: String,
    /// Broker the paymaster provisions its own identity at.
    pub broker: String,
    /// Fallback IdPs this paymaster accepts (spec §8.1).
    pub accepted_fallbacks: Vec<String>,
    /// Dev mode: pinned-issuer verification (`PAY_TRUST_ISSUER=domain=key`)
    /// with no status checks, and private status hosts allowed. Never in
    /// production.
    pub dev: bool,
    /// `domain=<typed key>` pairs (`mldsa44:<base64url>`) pinned as accepted fallbacks for
    /// the dev path (comma separated).
    pub trust_issuers: Vec<(String, String)>,
    /// Account currency (ISO 4217). One currency per deployment in v1.
    pub currency: String,
    /// Where the paymaster's identity credential lives (dokku: /data).
    pub data_dir: String,
    /// The SBO database the paymaster writes to (audience of its chain warrant).
    pub chain_audience: String,
    /// The handle the paymaster asks the approver for.
    pub handle: String,
    /// The paymaster's fee per agreement (decimal string), published in its
    /// listing. A commit whose terms pay less is refused.
    pub fee: String,
    /// The name people see for this paymaster, published in its listing.
    pub name: String,
    /// The sbo-daemon that reads the database and submits writes for it.
    pub daemon: String,
    /// Repo selector passed to the daemon (defaults to the chain audience).
    pub repo: String,
    /// How long the named adjudicator has to rule after a dispute before both
    /// parties may name another, in seconds on the record's clock. Published
    /// in the listing. Keep it longer than an adjudicator's own window for
    /// the other party to answer, or the parties could replace it at the
    /// moment it first becomes able to rule.
    pub ruling_window_secs: i64,
    /// Offer test credit as a funding source: a manager holding `pay:fund`
    /// may add it. Off in a deployment with a real rail.
    pub test_credit: bool,
    /// Most one request may add, in minor units.
    pub test_credit_max_minor: i64,
    /// Balance ceiling for self-credit, in minor units.
    pub test_credit_ceiling_minor: i64,
    /// How long a hold lasts, in seconds (`holds.secs` in the listing). 0:
    /// this paymaster places no holds.
    pub hold_secs: i64,
    /// The card fee, taken from what a payee receives: a fixed amount
    /// (decimal string) plus basis points of the price charged. Both 0 on
    /// test credit.
    pub card_fee_fixed: String,
    pub card_fee_bps: i64,
    /// `deal_limit.base` (decimal string): the largest price approved for a
    /// person with no deals yet, raised by as much for each deal done.
    pub deal_limit_base: String,
}

impl Config {
    pub fn from_env() -> Self {
        let get = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.to_string());
        let port: u16 = get("PAY_PORT", "3300").parse().expect("PAY_PORT");
        let dev = matches!(get("PAY_DEV", "").as_str(), "1" | "true" | "yes");
        let trust_issuers = get("PAY_TRUST_ISSUER", "")
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .filter_map(|s| {
                let (d, k) = s.trim().split_once('=')?;
                Some((d.to_string(), k.to_string()))
            })
            .collect();
        Self {
            port,
            origin: get("PAY_ORIGIN", &format!("http://localhost:{port}")),
            database_path: get("DATABASE_PATH", "paymaster.db"),
            admin_token: get("ADMIN_TOKEN", ""),
            broker: get("BROKER", "https://browserid.me"),
            accepted_fallbacks: get("PAY_ACCEPTED_FALLBACKS", "browserid.me")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            dev,
            trust_issuers,
            currency: get("PAY_CURRENCY", "USD"),
            data_dir: get("PAY_DATA_DIR", "./pay-data"),
            chain_audience: get("PAY_CHAIN_AUDIENCE", chain::DEFAULT_REPO),
            handle: get("PAY_HANDLE", "paymaster"),
            fee: get("PAY_FEE", "0.50"),
            name: get("PAY_NAME", "Paymaster"),
            daemon: get("DAEMON", "https://da.sandmill.org"),
            repo: env::var("REPO").unwrap_or_else(|_| get("PAY_CHAIN_AUDIENCE", chain::DEFAULT_REPO)),
            ruling_window_secs: get("PAY_RULING_WINDOW_SECS", "21600").parse().expect("PAY_RULING_WINDOW_SECS"),
            test_credit: !matches!(get("PAY_TEST_CREDIT", "1").as_str(), "0" | "false" | "no"),
            test_credit_max_minor: money_minor(&get("PAY_TEST_CREDIT_MAX", "500.00"), 50_000),
            test_credit_ceiling_minor: money_minor(&get("PAY_TEST_CREDIT_CEILING", "1000.00"), 100_000),
            hold_secs: get("PAY_HOLD_SECS", "604800").parse().expect("PAY_HOLD_SECS"),
            card_fee_fixed: get("PAY_CARD_FEE_FIXED", "0.00"),
            card_fee_bps: get("PAY_CARD_FEE_BPS", "0").parse().expect("PAY_CARD_FEE_BPS"),
            deal_limit_base: get("PAY_DEAL_LIMIT_BASE", "100.00"),
        }
    }
}

/// A decimal-string money setting in minor units, falling back when malformed.
pub fn money_minor(v: &str, fallback: i64) -> i64 {
    browserid_core::device::parse_money_minor(v).map(|m| m as i64).unwrap_or(fallback)
}
