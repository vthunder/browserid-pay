//! browserid-pay paymaster.
//!
//! Holds a person's funds. Direct payments are capped per warrant
//! (`/api/pay`). Money for an agreement is committed when the person's
//! manager asks, under the ceiling in the grant it holds, and paid out from
//! what the record says happened. An agent never holds funds and never signs
//! in here.

mod accounts;
mod agreements;
mod config;
mod db;
mod grant;
mod pay;
mod publish;
mod session;
mod verify;

use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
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
    /// Last self-serve deposit per account (rate limit).
    deposits: Arc<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>>,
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
    db.with(|c| accounts::schema(c))?;
    db.with(|c| agreements::schema(c))?;
    anyhow::ensure!(browserid_core::device::parse_money_minor(&cfg.fee).is_some(), "PAY_FEE must be a decimal amount");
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
    let reader: Arc<dyn chain::ChainReader> = Arc::new(chain::DaemonReader::new(&cfg.daemon, &cfg.repo));
    let writer: Arc<dyn chain::ChainWriter> = match std::env::var("PAY_SUBMIT_URL") {
        Ok(url) if cfg.dev => Arc::new(chain::DaemonWriter::at_url(&url)),
        _ => Arc::new(chain::DaemonWriter::new(&cfg.daemon, &cfg.repo)),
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
    let app = App { cfg: Arc::new(cfg.clone()), db, verify: Arc::new(verify), publisher: publisher.clone(), identity: identity.clone(), reader: reader.clone(), deposits: Default::default(), seal: seal.clone() };

    // Load the identity, or provision it in the background (prints the approval
    // URL). In dev mode without a credential nothing is provisioned unless
    // PAY_PROVISION=1 — the demo runs without a chain identity.
    let boot_cfg = cfg.clone();
    // The abandonment sweep: the only place money moves without anyone asking,
    // so it runs slowly and says loudly what it did. Hourly is plenty for a
    // clock measured in days.
    {
        let app = app.clone();
        tokio::spawn(async move {
            // Our own timer only decides when to check. What is due is
            // decided by the record's time; if that cannot be read, nothing
            // is split.
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                // Nothing is committed before the paymaster has its identity.
                let Some(me) = app.identity.email().await else { continue };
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
        .route("/", get(index))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/setup", get(api_setup))
        .route("/api/login", post(api_login))
        .route("/api/logout", post(api_logout))
        .route("/api/me", get(api_me))
        .route("/api/pay", post(api_pay))
        .route("/admin/credit", post(admin_credit))
        .route("/api/deposit", post(api_deposit))
        .route("/admin/account", post(admin_account))
        .route("/.well-known/paymaster", get(well_known))
        .route("/api/accounts/setup", post(accounts_setup))
        .route("/api/accounts/status", post(accounts_status))
        .route("/setup", get(setup_page).post(setup_submit))
        .route("/api/commit", post(api_commit))
        .route("/api/agreements/:id/look", post(agreement_look))
        .route("/api/agreements/:id", get(agreement_get))
        .with_state(app)
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

async fn index(State(app): State<App>) -> Html<String> {
    Html(
        include_str!("../static/index.html")
            .replace("{{BROKER}}", &app.cfg.broker)
            .replace("{{ORIGIN}}", &app.cfg.origin)
            .replace("{{CURRENCY}}", &app.cfg.currency)
            .replace("{{INDEX}}", app.cfg.index_origin.trim_end_matches('/')),
    )
}

/// Provisioning status: the paymaster's identity, or the pending approval.
async fn api_setup(State(app): State<App>) -> Json<chain::SetupState> {
    Json(app.identity.state.lock().await.clone())
}

#[derive(Deserialize)]
struct LoginBody {
    presentation: String,
}

async fn api_login(State(app): State<App>, Json(body): Json<LoginBody>) -> Response {
    match app.verify.presentation(&body.presentation).await {
        Ok(v) if v.identity.grantee == v.identity.email && v.identity.manager.is_none() => {
            let token = session::issue(&app.cfg.session_secret, &v.identity.email);
            let secure = if app.cfg.origin.starts_with("https://") { "; Secure" } else { "" };
            (
                [(
                    header::SET_COOKIE,
                    format!("{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200{secure}", session::COOKIE),
                )],
                Json(json!({ "email": v.identity.email })),
            )
                .into_response()
        }
        Ok(_) => (StatusCode::FORBIDDEN, Json(json!({ "reason": "the ledger is for the account holder, not an agent" })))
            .into_response(),
        Err(e) => (StatusCode::UNAUTHORIZED, Json(json!({ "reason": e }))).into_response(),
    }
}

async fn api_logout() -> Response {
    (
        [(header::SET_COOKIE, format!("{}=; Path=/; HttpOnly; Max-Age=0", session::COOKIE))],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

fn session_identity(app: &App, headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    let token = session::from_header(cookie)?;
    session::verify(&app.cfg.session_secret, token)
}

async fn api_me(State(app): State<App>, headers: HeaderMap) -> Response {
    let Some(identity) = session_identity(&app, &headers) else {
        return Json(json!({ "email": null })).into_response();
    };
    let account = app.db.account(&identity).ok().flatten();
    let now = db::now();
    let fm = pay::fmt_minor;

    // The account's ledger: every balance change, with the balance after
    // each, newest first.
    let ledger_rows = app.db.with(|c| Db::ledger_all(c, &identity)).unwrap_or_default();
    let ledger: Vec<_> = db::with_running_balance(&ledger_rows)
        .into_iter()
        .rev()
        .map(|(l, after)| {
            let agreement_id = l.reference.as_deref().and_then(|r| r.strip_prefix("escrow:")).map(String::from);
            json!({ "at": l.at, "delta": fm(l.delta_minor), "balance_after": fm(after), "kind": l.kind, "agreement_id": agreement_id, "memo": l.reference })
        })
        .collect();

    // Grants I signed for direct payments, grouped by the agent that holds
    // them.
    let warrants = app.db.warrants_for(&identity).unwrap_or_default();
    let mut agents: Vec<serde_json::Value> = Vec::new();
    for w in &warrants {
        let since = db::window_start(w.iat, w.window_secs, now);
        let spent = app.db.with(|c| Db::spent_since(c, &w.key, since)).unwrap_or(0);
        let counterparties: Option<serde_json::Value> = w.counterparties.as_deref().and_then(|j| serde_json::from_str(j).ok());
        let grant = json!({
            "scope": w.scope, "cap": fm(w.cap_minor), "currency": w.currency, "window_secs": w.window_secs,
            "spent": fm(spent), "remaining": fm((w.cap_minor - spent).max(0)),
            "window_resets_at": w.window_secs.map(|s| since + s), "exp": w.exp,
            "agreement_id": w.agreement_id, "counterparties": counterparties, "key": w.key,
        });
        match agents.iter_mut().find(|a| a["identity"] == w.grantee) {
            Some(a) => a["grants"].as_array_mut().expect("array").push(grant),
            None => agents.push(json!({ "identity": w.grantee, "grants": [grant] })),
        }
    }

    // Agreements my account pays for or is paid through, with the money
    // that moved.
    let mine = app.db.with(|c| agreements::for_account(c, &identity)).unwrap_or_default();
    let agreements: Vec<_> = mine
        .iter()
        .map(|e| {
            let (role, my_agent, their_agent, counterparty) = match (e.payer_account == identity, e.payee_account == identity) {
                (true, true) => ("both", &e.payer, &e.payee, identity.clone()),
                (false, true) => ("payee", &e.payee, &e.payer, e.payer_account.clone()),
                _ => ("payer", &e.payer, &e.payee, e.payee_account.clone()),
            };
            let moved = app.db.with(|c| Db::ledger_by_reference(c, &format!("escrow:{}", e.id))).unwrap_or_default();
            let sum = |kind: &str| -> i64 { moved.iter().filter(|r| r.kind == kind).map(|r| r.delta_minor).sum() };
            let money = json!({
                "locked": fm(-sum("escrow_lock")),
                "released_to_payee": fm(sum("escrow_release")),
                "refunded_to_payer": fm(sum("escrow_refund")),
                "fees_paid": fm(sum("paymaster_fee") + sum("adjudicator_fee")),
                "contribution_paid": fm(sum("contribution")),
            });
            json!({
                "id": e.id, "state": e.state, "role": role, "counterparty": counterparty,
                "my_agent": my_agent, "their_agent": their_agent, "adjudicator": e.adjudicator, "manager": e.manager,
                "price": fm(e.price_minor),
                "fees": { "paymaster": fm(e.paymaster_fee_minor), "adjudicator": fm(e.adjudicator_fee_minor) },
                "contribution": { "amount": fm(e.contribution_minor), "recipient": e.contribution_recipient },
                "currency": e.currency, "locked_at": e.committed_at, "settled_at": e.settled_at, "outcome": e.outcome,
                // The ruling as this paymaster opened it: shown to the people
                // behind the two parties and to nobody else.
                "ruling": e.ruling_for_the_parties(), "ruling_refused": e.refused,
                "money": money,
                "links": { "index": format!("{}/v1/agreements/{}", app.cfg.index_origin.trim_end_matches('/'), e.id) },
            })
        })
        .collect();

    let receipts: Vec<_> = app
        .db
        .receipts_for(&identity, 100)
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let agreement_id = if r.kind.starts_with("escrow:") { r.memo.clone() } else { None };
            json!({
                "id": r.id, "kind": r.kind, "grantor": r.grantor, "grantee": r.grantee,
                "amount": fm(r.amount_minor), "currency": r.currency,
                "payee": r.payee, "memo": r.memo, "at": r.at, "agreement_id": agreement_id,
            })
        })
        .collect();

    // Funding sources, not "deposit": a source either PUSHES funds in ahead of
    // time (`mode: "deposit"` — test credit today, a chain address or a bank
    // transfer later) or is CHARGED on demand when money is needed (`mode:
    // "charge"` — a card at a commit). The page renders the list, so a
    // charge-mode source drops in without reshaping it.
    let balance_minor = account.as_ref().map(|a| a.balance_minor).unwrap_or(0);
    let mut sources = vec![];
    if app.cfg.test_credit {
        sources.push(json!({
            "id": "test_credit", "kind": "test_credit", "mode": "deposit",
            "label": "Test credit",
            "note": "Play money until a real rail lands. It spends like any balance here.",
            "available": fm((app.cfg.test_credit_ceiling_minor - balance_minor).clamp(0, app.cfg.test_credit_max_minor)),
            "max_per_request": fm(app.cfg.test_credit_max_minor),
            "ceiling": fm(app.cfg.test_credit_ceiling_minor),
        }));
    }

    Json(json!({
        "email": identity,
        "currency": app.cfg.currency,
        "balance": fm(balance_minor),
        "can_pay": account.as_ref().is_some_and(|a| a.can_pay),
        "can_be_paid": account.as_ref().is_some_and(|a| a.can_be_paid),
        "funding": { "sources": sources, "test_credit_enabled": app.cfg.test_credit },
        "ledger": ledger,
        "agents": agents,
        "agreements": agreements,
        "receipts": receipts,
    }))
    .into_response()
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

#[derive(Deserialize)]
struct DepositBody {
    amount: String,
}

/// Self-serve funding from the page. Authenticated by the SESSION (never the
/// admin token), gated by `PAY_TEST_CREDIT`, and bounded three ways: per
/// request, by a balance ceiling, and by a short cooldown — this mints money
/// out of nothing, so the limits are the whole safety story.
async fn api_deposit(State(app): State<App>, headers: HeaderMap, Json(body): Json<DepositBody>) -> Response {
    let Some(identity) = session_identity(&app, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "not_signed_in" }))).into_response();
    };
    if !app.cfg.test_credit {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "test_credit_disabled", "detail": "this paymaster offers no self-serve funding" }))).into_response();
    }
    let Some(minor) = browserid_core::device::parse_money_minor(&body.amount).map(|m| m as i64) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "bad_amount" }))).into_response();
    };
    if minor <= 0 || minor > app.cfg.test_credit_max_minor {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "amount_out_of_range",
            "detail": format!("between 0.01 and {} per request", pay::fmt_minor(app.cfg.test_credit_max_minor)) }))).into_response();
    }
    // One top-up a minute per account, and never past the ceiling.
    {
        let mut last = app.deposits.lock().expect("deposits");
        let now = std::time::Instant::now();
        last.retain(|_, t: &mut std::time::Instant| now.duration_since(*t).as_secs() < 3600);
        if let Some(t) = last.get(&identity) {
            let wait = 60u64.saturating_sub(now.duration_since(*t).as_secs());
            if wait > 0 {
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "rate_limited", "detail": format!("try again in {wait}s") }))).into_response();
            }
        }
        last.insert(identity.clone(), now);
    }
    let currency = app.cfg.currency.clone();
    let ceiling = app.cfg.test_credit_ceiling_minor;
    let res = app.db.with(|c| {
        let have = c
            .query_row("SELECT balance_minor FROM accounts WHERE identity=?1", rusqlite::params![identity], |r| r.get::<_, i64>(0))
            .unwrap_or(0);
        if have + minor > ceiling {
            return Ok(Err(json!({ "error": "ceiling_reached",
                "detail": format!("test credit stops at {} per account; this account holds {}", pay::fmt_minor(ceiling), pay::fmt_minor(have)) })));
        }
        let id = format!("dep_{}", pay::random_id());
        let bal = Db::adjust(c, &identity, &currency, minor, "credit", Some(&id))?;
        Db::insert_receipt(
            c,
            &db::Receipt {
                id,
                kind: "credit".into(),
                grantor: identity.clone(),
                grantee: identity.clone(),
                warrant_key: None,
                amount_minor: minor,
                currency: currency.clone(),
                payee: None,
                memo: Some("test credit".into()),
                at: db::now(),
            },
        )?;
        Ok(Ok(bal))
    });
    match res {
        Ok(Ok(bal)) => Json(json!({ "balance": pay::fmt_minor(bal) })).into_response(),
        Ok(Err(e)) => (StatusCode::FORBIDDEN, Json(e)).into_response(),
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

/// The operator sets up an account it runs itself (the contribution fund,
/// say), or turns a choice off.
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
        "no_grant" | "not_your_agent" | "over_ceiling" => StatusCode::FORBIDDEN,
        "not_found" => StatusCode::NOT_FOUND,
        "no_contract" | "payee_not_set_up" | "adjudicator_not_set_up" | "recipient_not_set_up" => StatusCode::CONFLICT,
        "bad_request" | "wrong_paymaster" | "terms_mismatch" | "fee_too_low" | "unsupported_currency" => StatusCode::BAD_REQUEST,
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

async fn accounts_setup(State(app): State<App>, Json(b): Json<PresentationBody>) -> Response {
    match accounts::setup(&app.verify, &app.db, &app.cfg.origin, &b.presentation).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => refused(e),
    }
}

async fn accounts_status(State(app): State<App>, Json(b): Json<PresentationBody>) -> Response {
    match accounts::status(&app.verify, &app.db, app.reader.as_ref(), &b.presentation).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
struct SetupQuery {
    #[serde(default)]
    t: String,
}

#[derive(Deserialize)]
struct SetupForm {
    #[serde(default)]
    pay: Option<String>,
    #[serde(default)]
    payout: Option<String>,
}

/// A setup page response: framed only by who the operator listed, never
/// cached, and never leaking its link through a referrer.
fn setup_response(app: &App, status: StatusCode, html: String) -> Response {
    let csp = HeaderValue::from_str(&format!("frame-ancestors {}", app.cfg.frame_ancestors)).unwrap_or(HeaderValue::from_static("frame-ancestors 'none'"));
    (
        status,
        [
            (header::CONTENT_SECURITY_POLICY, csp),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
        ],
        Html(html),
    )
        .into_response()
}

async fn setup_page(State(app): State<App>, axum::extract::Query(q): axum::extract::Query<SetupQuery>) -> Response {
    let found = app.db.with(|c| {
        let Some(account) = accounts::setup_token_account(c, &q.t, db::now())? else { return Ok(None) };
        let f = accounts::flags(c, &account)?;
        Ok(Some((account, f)))
    });
    match found {
        Ok(Some((account, f))) => setup_response(&app, StatusCode::OK, accounts::setup_page(&q.t, &account, f)),
        Ok(None) => setup_response(&app, StatusCode::GONE, accounts::setup_gone_page()),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn setup_submit(State(app): State<App>, axum::extract::Query(q): axum::extract::Query<SetupQuery>, axum::Form(form): axum::Form<SetupForm>) -> Response {
    let on = |v: &Option<String>| v.as_deref() == Some("on");
    match app.db.with(|c| accounts::use_setup_token(c, &q.t, db::now(), &app.cfg.currency, on(&form.pay), on(&form.payout))) {
        Ok(Some((account, f))) => setup_response(&app, StatusCode::OK, accounts::setup_done_page(&account, f)),
        Ok(None) => setup_response(&app, StatusCode::GONE, accounts::setup_gone_page()),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// A manager commits a person's money to an agreement their agent made.
async fn api_commit(State(app): State<App>, Json(req): Json<agreements::CommitRequest>) -> Response {
    let Some(me) = app.identity.email().await else { return not_provisioned() };
    match agreements::commit(&app.ctx(&me), req).await {
        // A repeat gets the first answer, whatever has happened since.
        Ok(_) => Json(json!({ "state": "committed" })).into_response(),
        Err(e) => refused(e),
    }
}

/// Anyone may tell the paymaster to look at an agreement it has committed
/// money to. It reads the record and acts on what is there.
async fn agreement_look(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    // An id it has committed nothing to is refused before anything is read.
    match app.db.with(|c| agreements::get(c, &id)) {
        Ok(Some(_)) => {}
        Ok(None) => return refused(grant::refuse("not_found", id)),
        Err(e) => return refused(grant::refuse("internal", e.to_string())),
    }
    let Some(me) = app.identity.email().await else { return not_provisioned() };
    match agreements::look(&app.ctx(&me), &id).await {
        Ok(e) => Json(agreements::look_view(&e)).into_response(),
        Err(e) => refused(e),
    }
}

async fn agreement_get(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    match app.db.with(|c| agreements::get(c, &id)) {
        Ok(Some(e)) => Json(agreements::public_view(&e)).into_response(),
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
    use crate::agreements::tests::{cfg, presentation, FakeChain, ME, ORIGIN};
    use axum::extract::Query;
    use browserid_core::device::ScopeEntry;
    use browserid_core::KeyPair;

    struct Quiet;
    #[async_trait::async_trait]
    impl agreements::Publisher for Quiet {
        async fn committed(&self, _: &str) {}
        async fn settled(&self, _: &str, _: &str) {}
        async fn attest_settled(&self, _: &str, _: (&str, &str), _: &str, _: i64, _: &str) {}
        async fn adjudicator_replaced(&self, _: &str, _: &str, _: &str) {}
    }

    fn app(frame_ancestors: &str) -> (App, KeyPair) {
        let issuer = KeyPair::generate();
        let mut cfg = cfg(&issuer);
        cfg.frame_ancestors = frame_ancestors.into();
        let db = Db::open(":memory:").unwrap();
        db.with(|c| accounts::schema(c)).unwrap();
        db.with(|c| agreements::schema(c)).unwrap();
        let app = App {
            verify: Arc::new(verify::Verify::new(&cfg).unwrap()),
            cfg: Arc::new(cfg),
            db,
            publisher: Arc::new(Quiet),
            deposits: Default::default(),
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
    async fn the_setup_page_is_framed_only_by_who_the_operator_lists_and_its_link_works_once() {
        let (app, issuer) = app("https://market.test https://other.test");
        let own = presentation(&issuer, "fund@dsp.test", "fund@dsp.test", vec![ScopeEntry::Bare("login".into())], 40);
        let r = accounts_setup(State(app.clone()), Json(PresentationBody { presentation: own })).await;
        assert_eq!(r.status(), StatusCode::OK);
        let v = json_body(r).await;
        assert_eq!(v["expires_in"], 600);
        let t = v["setup_url"].as_str().unwrap().strip_prefix(&format!("{ORIGIN}/setup?t=")).expect("under the origin").to_string();

        let page = setup_page(State(app.clone()), Query(SetupQuery { t: t.clone() })).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(page.headers()[header::CONTENT_SECURITY_POLICY], "frame-ancestors https://market.test https://other.test");
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
        let html = body(page).await;
        assert!(html.contains("fund@dsp.test") && html.contains("test credit"), "{html}");

        // Only what was ticked is turned on.
        let form = |payout: bool| axum::Form(SetupForm { pay: None, payout: payout.then(|| "on".to_string()) });
        let done = setup_submit(State(app.clone()), Query(SetupQuery { t: t.clone() }), form(true)).await;
        assert_eq!(done.status(), StatusCode::OK);
        assert_eq!(done.headers()[header::CONTENT_SECURITY_POLICY], "frame-ancestors https://market.test https://other.test");
        let account = app.db.account("fund@dsp.test").unwrap().unwrap();
        assert_eq!((account.can_pay, account.can_be_paid), (false, true));

        // The link is spent: neither the page nor the form answers again.
        assert_eq!(setup_page(State(app.clone()), Query(SetupQuery { t: t.clone() })).await.status(), StatusCode::GONE);
        let again = setup_submit(State(app.clone()), Query(SetupQuery { t }), axum::Form(SetupForm { pay: Some("on".into()), payout: None })).await;
        assert_eq!(again.status(), StatusCode::GONE);
        assert!(!app.db.account("fund@dsp.test").unwrap().unwrap().can_pay);
        assert_eq!(setup_page(State(app.clone()), Query(SetupQuery { t: String::new() })).await.status(), StatusCode::GONE);

        // With nobody listed, nobody may frame it.
        let (closed, _) = self::app("'none'");
        let r = setup_page(State(closed), Query(SetupQuery { t: "x".into() })).await;
        assert_eq!(r.headers()[header::CONTENT_SECURITY_POLICY], "frame-ancestors 'none'");
    }

    #[tokio::test]
    async fn the_well_known_document_is_the_listing() {
        let (app, _) = app("'none'");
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
                    "conformance": "browserid-pay-paymaster-v2" })
        );
    }

    #[tokio::test]
    async fn an_unknown_agreement_is_404_on_both_routes() {
        let (app, _) = app("'none'");
        app.identity.state.lock().await.identity = Some(ME.into());
        let id = format!("agr_{}", "A".repeat(43));
        let r = agreement_look(State(app.clone()), axum::extract::Path(id.clone())).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(r).await["error"], "not_found");
        assert_eq!(agreement_get(State(app.clone()), axum::extract::Path(id)).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_operator_sets_up_an_account_it_runs() {
        let (app, _) = app("'none'");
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
