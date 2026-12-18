//! browserid-pay paymaster.
//!
//! Holds a person's funds. Direct payments are capped per warrant
//! (`/api/pay`). A deal (agreement-v2) is approved when the person's manager
//! asks, under the ceiling in the grant it holds, and charged at completion
//! from what the record says happened. Escrow agreements (v1) already
//! committed still settle. An agent never holds funds and never signs in
//! here.

mod accounts;
mod agreements;
mod config;
mod db;
mod deals;
mod grant;
mod pay;
mod publish;
mod verify;

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use config::Config;
use db::Db;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
struct App {
    cfg: Arc<Config>,
    db: Db,
    verify: Arc<verify::Verify>,
    publisher: Arc<dyn agreements::Publisher>,
    /// Last test-credit funding per account (rate limit).
    funding: Arc<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>>,
    /// Deals being looked at again shortly after a party asked for a look.
    /// Deals being looked at every few seconds, and until when.
    following: Arc<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>>,
    identity: Arc<chain::Identity>,
    /// Reads agreements off the record: the record, not the caller, is what a
    /// commit is checked against and what a settlement is decided from.
    reader: Arc<dyn chain::ChainReader>,
    /// The key rulings are sealed to for this paymaster; its public half is
    /// in the listing.
    seal: Arc<chain::seal::SealKey>,
}

impl App {
    /// Everything a commit or a look needs. `me` is this paymaster's
    /// identity on the record.
    fn ctx<'a>(&'a self, me: &'a str) -> agreements::Ctx<'a> {
        agreements::Ctx {
            verify: &self.verify,
            db: &self.db,
            publisher: self.publisher.as_ref(),
            reader: self.reader.as_ref(),
            identity: me,
            currency: &self.cfg.currency,
            fee_minor: fee_minor(&self.cfg),
            ruling_window_secs: self.cfg.ruling_window_secs,
            seal: &self.seal,
            hold_secs: self.cfg.hold_secs,
            card_fee_fixed_minor: config::money_minor(&self.cfg.card_fee_fixed, 0),
            card_fee_bps: self.cfg.card_fee_bps,
            deal_limit_base_minor: config::money_minor(&self.cfg.deal_limit_base, 10_000),
        }
    }
}

/// The listed fee in minor units. A fee that does not parse is refused at
/// startup, so this is always the configured one.
fn fee_minor(cfg: &Config) -> i64 {
    browserid_core::device::parse_money_minor(&cfg.fee).map(|m| m as i64).unwrap_or(i64::MAX)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();
    let cfg = Config::from_env();
    if cfg.dev {
        tracing::warn!("PAY_DEV=1: pinned issuers, no status checks — never in production");
    }
    carry_over_old_name(std::path::Path::new(&cfg.database_path));
    let db = Db::open(&cfg.database_path)?;
    db.with(|c| agreements::schema(c))?;
    db.with(|c| deals::schema(c))?;
    anyhow::ensure!(browserid_core::device::parse_money_minor(&cfg.fee).is_some(), "PAY_FEE must be a decimal amount");
    anyhow::ensure!(browserid_core::device::parse_money_minor(&cfg.card_fee_fixed).is_some(), "PAY_CARD_FEE_FIXED must be a decimal amount");
    anyhow::ensure!(browserid_core::device::parse_money_minor(&cfg.deal_limit_base).is_some(), "PAY_DEAL_LIMIT_BASE must be a decimal amount");
    let verify = verify::Verify::new(&cfg)?;

    // The paymaster's own chain identity: provisioned once (a human approves
    // at the broker; see /api/setup), then it posts its listing, its
    // `committed` and `settled` entries and settlement attestations through
    // the daemon. `PAY_SUBMIT_URL` points
    // a dev build at a stub daemon's submit route.
    let data = std::path::PathBuf::from(&cfg.data_dir);
    std::fs::create_dir_all(&data)?;
    carry_over_old_name(&data.join("paymaster-credential.json"));
    let identity = Arc::new(chain::Identity::new(data.join("paymaster-credential.json")));
    // When the repo is a record's address (https://…), read and write the
    // Dulybound record instead of an SBO daemon.
    let (reader, writer): (Arc<dyn chain::ChainReader>, Arc<dyn chain::ChainWriter>) = match chain::record::open(&cfg.repo, identity.clone(), cfg.dev)? {
        Some(record) => record,
        None => (
            Arc::new(chain::DaemonReader::new(&cfg.daemon, &cfg.repo)),
            match std::env::var("PAY_SUBMIT_URL") {
                Ok(url) if cfg.dev => Arc::new(chain::DaemonWriter::at_url(&url)),
                _ => Arc::new(chain::DaemonWriter::new(&cfg.daemon, &cfg.repo)),
            },
        ),
    };
    let publisher = Arc::new(publish::ChainPublisher {
        identity: identity.clone(),
        writer: writer.clone(),
        chain_audience: cfg.chain_audience.clone(),
    });
    // The sealing key an adjudicator seals this paymaster's copy of a ruling
    // to. One current key: replacing this file rotates it (the listing is
    // posted again at the next start), and a ruling sealed to the old key
    // and not yet settled is then refused, so rotate when none is waiting.
    let seal = Arc::new(chain::seal::SealKey::load_or_create(&data.join("paymaster-seal-key.json"))?);
    let app = App { cfg: Arc::new(cfg.clone()), db, verify: Arc::new(verify), publisher: publisher.clone(), identity: identity.clone(), reader: reader.clone(), funding: Default::default(), following: Default::default(), seal: seal.clone() };

    // Load the identity, or provision it in the background (prints the approval
    // URL). In dev mode without a credential nothing is provisioned unless
    // PAY_PROVISION=1 — the demo runs without a chain identity.
    let boot_cfg = cfg.clone();
    // The deal timer: every minute it applies the clock of each open deal
    // and retries what is owed. It also runs v1's abandonment sweep for
    // escrow agreements still committed, which says loudly what it did.
    {
        let app = app.clone();
        tokio::spawn(async move {
            // Our own timer only decides when to check. What is due is
            // decided by the record's time; if that cannot be read, nothing
            // moves.
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                // Nothing is approved before the paymaster has its identity.
                let Some(me) = app.identity.email().await else { continue };
                deals::tick(&app.ctx(&me)).await;
                let swept = agreements::sweep_due(&app.ctx(&me)).await;
                if !swept.is_empty() {
                    tracing::warn!(count = swept.len(), ?swept, "abandonment sweep split agreements");
                }
            }
        });
    }

    tokio::spawn(async move {
        // `Ok(true)` only means a credential was found — not that it is for the
        // ledger we are configured to write to. Re-provision when it is not.
        let loaded = identity.load().await;
        let loaded = match loaded {
            Ok(true) if !identity.has_audience(&boot_cfg.chain_audience).await => {
                tracing::warn!(
                    audience = %boot_cfg.chain_audience,
                    "stored credential holds no warrant for this ledger — re-provisioning"
                );
                Ok(false)
            }
            other => other,
        };
        match loaded {
            Ok(true) => {}
            Ok(false) if boot_cfg.dev && std::env::var("PAY_PROVISION").is_err() => {
                tracing::warn!("PAY_DEV without a credential: chain writes are dropped (set PAY_PROVISION=1 to provision)");
                return;
            }
            Ok(false) => {
                if let Err(e) = identity.provision(&boot_cfg.broker, &publish::provision_spec(&boot_cfg)).await {
                    tracing::error!("provisioning failed: {e:#}");
                    identity.state.lock().await.error = Some(e.to_string());
                    return;
                }
            }
            Err(e) => {
                tracing::error!("loading identity: {e:#}");
                identity.state.lock().await.error = Some(e.to_string());
                return;
            }
        }
        if let Some(me) = identity.email().await {
            let want = publish::listing(&boot_cfg, &me, &seal);
            if let Err(e) = chain::ensure_listing(&identity, reader.as_ref(), writer.as_ref(), &boot_cfg.chain_audience, "paymasters", &want).await {
                tracing::error!("provider listing: {e:#}");
            }
        }
    });

    let router = router(app);

    let addr = format!("0.0.0.0:{}", cfg.port);
    tracing::info!(origin = %cfg.origin, %addr, "paymaster listening");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/setup", get(api_setup))
        .route("/api/pay", post(api_pay))
        .route("/admin/credit", post(admin_credit))
        .route("/admin/account", post(admin_account))
        .route("/.well-known/paymaster", get(well_known))
        .route("/api/accounts/status", post(accounts_status))
        .route("/api/accounts/fund", post(accounts_fund))
        .route("/api/approve", post(api_approve))
        .route("/api/commit", post(api_commit))
        .route("/api/agreements/:id/look", post(agreement_look))
        .route("/api/agreements/:id", get(agreement_get))
        .with_state(app)
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

/// Provisioning status: the paymaster's identity, or the pending approval.
async fn api_setup(State(app): State<App>) -> Json<chain::SetupState> {
    Json(app.identity.state.lock().await.clone())
}

async fn api_pay(State(app): State<App>, Json(req): Json<pay::PayRequest>) -> Response {
    match pay::pay(&app.verify, &app.db, &app.cfg.currency, req).await {
        Ok(r) => Json(json!({
            "receipt": {
                "id": r.id, "kind": r.kind, "grantor": r.grantor, "grantee": r.grantee,
                "amount": pay::fmt_minor(r.amount_minor), "currency": r.currency,
                "payee": r.payee, "memo": r.memo, "at": r.at,
            }
        }))
        .into_response(),
        Err(e) => {
            let code = match e.error {
                "verification_failed" | "revoked" => StatusCode::UNAUTHORIZED,
                "no_grant" | "cap_exceeded" => StatusCode::FORBIDDEN,
                "insufficient_funds" => StatusCode::PAYMENT_REQUIRED,
                "bad_request" | "unsupported_currency" => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (code, Json(e)).into_response()
        }
    }
}

#[derive(Deserialize)]
struct CreditBody {
    identity: String,
    amount: String,
    #[serde(default)]
    memo: Option<String>,
}

/// Admin test credit (v1: balances are play money until a real rail lands).
async fn admin_credit(State(app): State<App>, headers: HeaderMap, Json(body): Json<CreditBody>) -> Response {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    if app.cfg.admin_token.is_empty() || auth != format!("Bearer {}", app.cfg.admin_token) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "admin token" }))).into_response();
    }
    let Some(minor) = browserid_core::device::parse_money_minor(&body.amount) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "amount" }))).into_response();
    };
    let identity = body.identity.trim().to_string();
    let currency = app.cfg.currency.clone();
    let memo = body.memo.clone();
    let res = app.db.with(|c| {
        let id = format!("dep_{}", pay::random_id());
        let bal = Db::adjust(c, &identity, &currency, minor as i64, "credit", Some(&id))?;
        Db::insert_receipt(
            c,
            &db::Receipt {
                id,
                kind: "credit".into(),
                grantor: identity.clone(),
                grantee: identity.clone(),
                warrant_key: None,
                amount_minor: minor as i64,
                currency: currency.clone(),
                payee: None,
                memo,
                at: db::now(),
            },
        )?;
        Ok(bal)
    });
    match res {
        Ok(bal) => Json(json!({ "balance": pay::fmt_minor(bal) })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response(),
    }
}

fn admin(app: &App, headers: &HeaderMap) -> bool {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    !app.cfg.admin_token.is_empty() && auth == format!("Bearer {}", app.cfg.admin_token)
}

#[derive(Deserialize)]
struct AccountBody {
    account: String,
    #[serde(default)]
    can_pay: Option<bool>,
    #[serde(default)]
    can_be_paid: Option<bool>,
}

/// The operator sets the v1 choices on an account (escrow agreements still
/// committed read them).
async fn admin_account(State(app): State<App>, headers: HeaderMap, Json(body): Json<AccountBody>) -> Response {
    if !admin(&app, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "admin token" }))).into_response();
    }
    let account = body.account.trim().to_string();
    if account.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "account" }))).into_response();
    }
    match app.db.with(|c| Ok(accounts::set_flags(c, &account, &app.cfg.currency, body.can_pay, body.can_be_paid)?)) {
        Ok(f) => Json(json!({ "account": account, "can_pay": f.can_pay, "can_be_paid": f.can_be_paid })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response(),
    }
}

fn refusal_status(e: &grant::Refusal) -> StatusCode {
    match e.error {
        "verification_failed" => StatusCode::UNAUTHORIZED,
        "payment_failed" => StatusCode::PAYMENT_REQUIRED,
        "no_grant" | "not_your_agent" | "over_ceiling" | "over_deal_limit" | "open_debt" | "test_credit_disabled" | "ceiling_reached" => StatusCode::FORBIDDEN,
        "not_found" => StatusCode::NOT_FOUND,
        "escrow_retired" => StatusCode::GONE,
        "rate_limited" => StatusCode::TOO_MANY_REQUESTS,
        "no_contract" | "payee_not_set_up" | "adjudicator_not_set_up" | "recipient_not_set_up" => StatusCode::CONFLICT,
        "bad_request" | "wrong_paymaster" | "terms_mismatch" | "fee_too_low" | "unsupported_currency" | "bad_schedule" | "holds_not_offered" | "does_not_fit_hold" | "amount_out_of_range" => StatusCode::BAD_REQUEST,
        "record_unavailable" | "not_provisioned" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn refused(e: grant::Refusal) -> Response {
    (refusal_status(&e), Json(e)).into_response()
}

fn not_provisioned() -> Response {
    refused(grant::refuse("not_provisioned", "this paymaster has no identity on the record yet"))
}

/// The paymaster's listing, the same document it posts to the record. A
/// client that picked this paymaster by identity checks the two agree.
async fn well_known(State(app): State<App>) -> Response {
    match app.identity.email().await {
        Some(me) => Json(publish::listing(&app.cfg, &me, &app.seal)).into_response(),
        None => not_provisioned(),
    }
}

#[derive(Deserialize)]
struct PresentationBody {
    presentation: String,
}

async fn accounts_status(State(app): State<App>, Json(b): Json<PresentationBody>) -> Response {
    match accounts::status(&app.verify, &app.db, app.reader.as_ref(), &app.cfg.currency, &b.presentation).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
struct FundBody {
    presentation: String,
    amount: String,
}

/// Test credit under `pay:fund`. Funding retries the account's failed
/// charges at once.
async fn accounts_fund(State(app): State<App>, Json(b): Json<FundBody>) -> Response {
    let tc = accounts::TestCredit {
        on: app.cfg.test_credit,
        max_minor: app.cfg.test_credit_max_minor,
        ceiling_minor: app.cfg.test_credit_ceiling_minor,
        currency: &app.cfg.currency,
        last: &app.funding,
    };
    match accounts::fund(&app.verify, &app.db, &tc, &b.presentation, &b.amount).await {
        Ok((account, _)) => {
            let me = app.identity.email().await.unwrap_or_default();
            let cx = app.ctx(&me);
            match cx.reader.now().await {
                Ok(now) => deals::retry_accounts(&cx, vec![account.clone()], now).await,
                Err(e) => tracing::warn!("funding {account}: cannot read the record's time, charges not retried: {e}"),
            }
            let bal = app.db.account(&account).ok().flatten().map(|a| a.balance_minor).unwrap_or(0);
            Json(json!({ "balance": pay::fmt_minor(bal) })).into_response()
        }
        Err(e) => refused(e),
    }
}

/// A manager asks the paymaster to approve a deal (agreement-v2).
async fn api_approve(State(app): State<App>, Json(req): Json<agreements::CommitRequest>) -> Response {
    let Some(me) = app.identity.email().await else { return not_provisioned() };
    match deals::approve(&app.ctx(&me), req).await {
        // A repeat gets the first answer, whatever has happened since.
        Ok(d) => Json(deals::approved_view(&d)).into_response(),
        Err(e) => refused(e),
    }
}

/// Escrow is retired: no new commit is taken.
async fn api_commit() -> Response {
    refused(grant::refuse("escrow_retired", "escrow is retired: ask for an approval (POST /api/approve) for a v 2 agreement"))
}

/// Which kind of agreement an id is here, if any.
enum Known {
    Deal,
    Escrow,
}

fn known(app: &App, id: &str) -> anyhow::Result<Option<Known>> {
    let (deal, escrow) = app.db.with(|c| Ok((deals::get(c, id)?.is_some(), agreements::get(c, id)?.is_some())))?;
    Ok(if deal { Some(Known::Deal) } else if escrow { Some(Known::Escrow) } else { None })
}

/// Anyone may tell the paymaster to look at an agreement it has approved or
/// committed money to. It reads the record and acts on what is there.
async fn agreement_look(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    // An id it knows nothing of is refused before anything is read.
    let kind = match known(&app, &id) {
        Ok(Some(k)) => k,
        Ok(None) => return refused(grant::refuse("not_found", id)),
        Err(e) => return refused(grant::refuse("internal", e.to_string())),
    };
    let Some(me) = app.identity.email().await else { return not_provisioned() };
    match kind {
        Known::Deal => match deals::look(&app.ctx(&me), &id).await {
            Ok(d) => {
                follow(&app, &me, &id, &d.state);
                Json(deals::look_view(&d)).into_response()
            }
            Err(e) => refused(e),
        },
        Known::Escrow => match agreements::look(&app.ctx(&me), &id).await {
            Ok(e) => Json(agreements::look_view(&e)).into_response(),
            Err(e) => refused(e),
        },
    }
}

/// A party asks for a look just after writing to the record (an
/// acknowledgement, a dispute), usually before the entry has landed, so the
/// first look finds nothing new. Look again every few seconds for a while,
/// until the deal is done: otherwise the charge waits for the minute timer.
/// Not until it merely moves: an earlier entry landing (the delivery, just
/// before the acknowledgement of it) moves it too.
/// Each request (a later acknowledgement, say) runs the watch for three
/// minutes from then.
fn follow(app: &App, me: &str, id: &str, state: &str) {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);
    const FOR: std::time::Duration = std::time::Duration::from_secs(180); // a write takes ~70 s to be final
    if deals::done_state(state) {
        return;
    }
    let until = std::time::Instant::now() + FOR;
    if app.following.lock().unwrap().insert(id.to_string(), until).is_some() {
        return; // already watched: it now runs until the new time
    }
    let (app, me, id) = (app.clone(), me.to_string(), id.to_string());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(EVERY).await;
            match deals::look(&app.ctx(&me), &id).await {
                Ok(d) if deals::done_state(&d.state) => break,
                Ok(_) => {}
                Err(e) => tracing::warn!(id, ?e, "following a deal"),
            }
            let mut following = app.following.lock().unwrap();
            if following.get(&id).is_none_or(|t| std::time::Instant::now() >= *t) {
                following.remove(&id);
                return;
            }
        }
        app.following.lock().unwrap().remove(&id);
    });
}

async fn agreement_get(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    let view = app.db.with(|c| {
        if let Some(d) = deals::get(c, &id)? {
            return Ok(Some(deals::public_view(&d)));
        }
        Ok(agreements::get(c, &id)?.map(|e| agreements::public_view(&e)))
    });
    match view {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => refused(grant::refuse("not_found", id)),
        Err(e) => refused(grant::refuse("internal", e.to_string())),
    }
}

/// The service was called the custodian before 2026-12. If `path` (whose file
/// name says paymaster) is missing and the same file under the old name is
/// there, rename it, with SQLite's side files, so a deployed volume keeps its
/// database and its identity across the rename.
fn carry_over_old_name(path: &std::path::Path) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
    if path.exists() || !name.contains("paymaster") {
        return;
    }
    let old = path.with_file_name(name.replace("paymaster", "custodian"));
    if !old.exists() {
        return;
    }
    for suffix in ["", "-wal", "-shm"] {
        let from = std::path::PathBuf::from(format!("{}{suffix}", old.display()));
        let to = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        if from.exists() {
            if let Err(e) = std::fs::rename(&from, &to) {
                tracing::warn!("could not rename {} to {}: {e}", from.display(), to.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agreements::tests::{cfg, FakeChain, ME, ORIGIN};
    use axum::http::HeaderValue;
    use browserid_core::KeyPair;

    struct Quiet;
    #[async_trait::async_trait]
    impl agreements::Publisher for Quiet {
        async fn committed(&self, _: &str) {}
        async fn settled(&self, _: &str, _: &str) {}
        async fn attest_settled(&self, _: &str, _: (&str, &str), _: &str, _: i64, _: &str) {}
        async fn adjudicator_replaced(&self, _: &str, _: &str, _: &str) {}
        async fn entry(&self, _: &str, _: &str, _: serde_json::Value) {}
        async fn attest(&self, _: &str, _: &str, _: serde_json::Value) {}
    }

    fn app() -> (App, KeyPair) {
        let issuer = KeyPair::generate();
        let cfg = cfg(&issuer);
        let db = Db::open(":memory:").unwrap();
        db.with(|c| agreements::schema(c)).unwrap();
        db.with(|c| deals::schema(c)).unwrap();
        let app = App {
            verify: Arc::new(verify::Verify::new(&cfg).unwrap()),
            cfg: Arc::new(cfg),
            db,
            publisher: Arc::new(Quiet),
            funding: Default::default(),
            following: Default::default(),
            identity: Arc::new(chain::Identity::new(std::path::PathBuf::from("/nonexistent/identity.json"))),
            reader: Arc::new(FakeChain::default()),
            seal: Arc::new(chain::seal::SealKey::from_secret([8u8; 64])),
        };
        (app, issuer)
    }

    async fn body(r: Response) -> String {
        String::from_utf8(axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap()
    }

    async fn json_body(r: Response) -> serde_json::Value {
        serde_json::from_str(&body(r).await).unwrap()
    }

    #[tokio::test]
    async fn retired_routes_are_gone() {
        let (app, _) = app();
        let r = api_commit().await;
        assert_eq!(r.status(), StatusCode::GONE);
        assert_eq!(json_body(r).await["error"], "escrow_retired");
        // The ledger page, its session routes and the setup page are not served.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
        let http = reqwest::Client::new();
        for (post, path) in [(false, "/"), (true, "/api/login"), (true, "/api/logout"), (false, "/api/me"), (true, "/api/deposit"), (true, "/api/accounts/setup"), (false, "/setup")] {
            let url = format!("http://{addr}{path}");
            let r = if post { http.post(&url).json(&json!({})).send().await } else { http.get(&url).send().await }.unwrap();
            assert_eq!(r.status().as_u16(), 404, "{path}");
        }
        assert_eq!(http.get(format!("http://{addr}/healthz")).send().await.unwrap().status().as_u16(), 200);
    }

    #[tokio::test]
    async fn the_well_known_document_is_the_listing() {
        let (app, _) = app();
        // No identity on the record yet: nothing to say, and nothing to commit to.
        assert_eq!(well_known(State(app.clone())).await.status(), StatusCode::SERVICE_UNAVAILABLE);
        app.identity.state.lock().await.identity = Some(ME.into());
        let r = well_known(State(app.clone())).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            json_body(r).await,
            json!({ "v": 1, "identity": ME, "name": "Paymaster", "origin": ORIGIN, "fee": { "amount": "0.50", "currency": "USD" },
                    "currencies": ["USD"], "ruling_window_secs": 21_600,
                    "sealing_key": app.seal.public_b64(), "sealing_scheme": "sealed-mlkem768-v1",
                    "conformance": "browserid-pay-paymaster-v3",
                    "holds": { "secs": 604_800 }, "card_fee": { "fixed": "0.00", "bps": 0 }, "deal_limit": { "base": "100.00" }, "test_credit": true })
        );
    }

    #[tokio::test]
    async fn an_unknown_agreement_is_404_on_both_routes() {
        let (app, _) = app();
        app.identity.state.lock().await.identity = Some(ME.into());
        let id = format!("agr_{}", "A".repeat(43));
        let r = agreement_look(State(app.clone()), axum::extract::Path(id.clone())).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(r).await["error"], "not_found");
        assert_eq!(agreement_get(State(app.clone()), axum::extract::Path(id)).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_operator_sets_up_an_account_it_runs() {
        let (app, _) = app();
        let mut headers = HeaderMap::new();
        let body = || Json(AccountBody { account: "fund@dsp.test".into(), can_pay: None, can_be_paid: Some(true) });
        assert_eq!(admin_account(State(app.clone()), headers.clone(), body()).await.status(), StatusCode::UNAUTHORIZED);
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer t"));
        let r = admin_account(State(app.clone()), headers.clone(), body()).await;
        assert_eq!(json_body(r).await, json!({ "account": "fund@dsp.test", "can_pay": false, "can_be_paid": true }));
        // And can turn a choice off again.
        let r = admin_account(State(app.clone()), headers, Json(AccountBody { account: "fund@dsp.test".into(), can_pay: None, can_be_paid: Some(false) })).await;
        assert_eq!(json_body(r).await["can_be_paid"], false);
    }
}
