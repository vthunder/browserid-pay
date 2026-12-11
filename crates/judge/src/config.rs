//! Process configuration, from the environment (dokku `config:set`).

use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    /// Public origin — the audience a party's presentation must name.
    pub origin: String,
    /// Persistent state dir: cases.db, judge-credential.json, judge-seal-key.json.
    pub data_dir: String,
    /// Broker that provisions the judge's identity and serves include.js.
    pub broker: String,
    /// Handle requested at provisioning (the approver may rename it).
    pub handle: String,
    /// The SBO database this judge rules on (warrant audience for chain writes).
    pub chain_audience: String,
    /// Daemon for reads (`/v1/*`).
    pub daemon: String,
    /// Paymasters the judge may deliver rulings to (warrant audiences requested at provisioning).
    pub paymasters: Vec<String>,
    pub accepted_fallbacks: Vec<String>,
    /// Published price per ruling (decimal, ISO 4217).
    pub price_amount: String,
    pub price_currency: String,
    pub anthropic_api_key: String,
    pub anthropic_model: String,
    /// Dev mode: pinned issuers, no status checks, no chain writes unless AVAIL_* is set.
    pub dev: bool,
    pub trust_issuers: Vec<(String, String)>,
    /// How long the counterparty has to respond to a dispute before the judge
    /// rules on the record as it stands, in seconds. Default an hour; 60s in
    /// dev. It is counted on the record's clock, not this service's: the
    /// window opens at the record's time when the case is filed and has passed
    /// once the record's time is past its end (browserid-pay-e1ou, -m0zt).
    pub response_window_secs: i64,
}

impl Config {
    pub fn from_env() -> Self {
        let get = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.to_string());
        let port: u16 = get("JUDGE_PORT", "3400").parse().expect("JUDGE_PORT");
        let dev = matches!(get("JUDGE_DEV", "").as_str(), "1" | "true" | "yes");
        let list = |k: &str, d: &str| -> Vec<String> {
            get(k, d).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        };
        Self {
            port,
            origin: get("JUDGE_ORIGIN", &format!("http://localhost:{port}")),
            data_dir: get("JUDGE_DATA_DIR", "./judge-data"),
            broker: get("BROKER", "https://browserid.me"),
            handle: get("JUDGE_HANDLE", "judge"),
            chain_audience: get("JUDGE_CHAIN_AUDIENCE", chain::DEFAULT_REPO),
            daemon: get("SBO_DAEMON", "https://da.sandmill.org"),
            paymasters: list("JUDGE_PAYMASTERS", "https://pay.dsp.fyi"),
            accepted_fallbacks: list("JUDGE_ACCEPTED_FALLBACKS", "browserid.me"),
            price_amount: get("JUDGE_PRICE", "5.00"),
            price_currency: get("JUDGE_CURRENCY", "USD"),
            anthropic_api_key: get("ANTHROPIC_API_KEY", ""),
            anthropic_model: get("JUDGE_MODEL", "claude-fable-5-1"),
            dev,
            response_window_secs: get("JUDGE_RESPONSE_WINDOW_SECS", if dev { "60" } else { "3600" }).parse().expect("JUDGE_RESPONSE_WINDOW_SECS"),
            trust_issuers: get("JUDGE_TRUST_ISSUER", "")
                .split(',')
                .filter_map(|s| s.trim().split_once('=').map(|(a, b)| (a.to_string(), b.to_string())))
                .collect(),
        }
    }
}
