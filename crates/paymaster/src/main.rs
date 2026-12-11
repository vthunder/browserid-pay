//! browserid-pay paymaster.
//!
//! Holds the human's funds; enforces per-warrant spend caps; settles onward.
//! The agent never holds funds; the payee never learns about browserid.

mod config;
mod db;
mod escrow;
mod pay;
mod reputation;
mod publish;
mod session;
mod verify;

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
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
    publisher: Arc<dyn escrow::Publisher>,
    /// Last self-serve deposit per account (rate limit).
    deposits: Arc<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>>,
    identity: Arc<chain::Identity>,
    reputation: Arc<reputation::Reputation>,
    /// Reads proposals and acceptances back off the ledger: the chain, not the
    /// caller, is what the lock is verified against (browserid-pay-3a8p).
    reader: Arc<dyn chain::ChainReader>,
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
    db.with(|c| escrow::schema(c))?;
    let verify = verify::Verify::new(&cfg)?;

    // The paymaster's own chain identity: provisioned once (a human approves
    // at the broker; see /api/setup), then it posts its listing, escrow locks
    // and settlement attestations through the daemon. `PAY_SUBMIT_URL` points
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
    let app = App { cfg: Arc::new(cfg.clone()), db, verify: Arc::new(verify), publisher: publisher.clone(), identity: identity.clone(), reputation: Arc::new(reputation::Reputation::new(cfg.dev)), reader: reader.clone(), deposits: Default::default() };

    // Load the identity, or provision it in the background (prints the approval
    // URL). In dev mode without a credential nothing is provisioned unless
    // PAY_PROVISION=1 — the demo runs without a chain identity.
    let boot_cfg = cfg.clone();
    // The abandonment sweep: the only place money moves without anyone asking,
    // so it runs slowly and says loudly what it did. Hourly is plenty for a
    // clock measured in days.
    {
        let db = app.db.clone();
        let publisher = publisher.clone();
        let reader = reader.clone();
        tokio::spawn(async move {
            // Our own timer only decides when to look. What is due is decided
            // by the record's time; if that cannot be read, nothing is swept.
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                let record_now = match reader.now().await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!("abandonment sweep: cannot read the record's time, skipping: {e}");
                        continue;
                    }
                };
                let swept = escrow::sweep_due(&db, publisher.as_ref(), record_now).await;
                if !swept.is_empty() {
                    tracing::warn!(count = swept.len(), ?swept, "abandonment sweep split escrows");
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
            let want = publish::listing(&boot_cfg, &me);
            if let Err(e) = chain::ensure_listing(&identity, reader.as_ref(), writer.as_ref(), &boot_cfg.chain_audience, "paymasters", &want).await {
                tracing::error!("provider listing: {e:#}");
            }
        }
    });

    let router = Router::new()
        .route("/", get(index))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/setup", get(api_setup))
        .route("/api/login", post(api_login))
        .route("/api/logout", post(api_logout))
        .route("/api/me", get(api_me))
        .route("/api/pay", post(api_pay))
        .route("/admin/credit", post(admin_credit))
        .route("/api/deposit", post(api_deposit))
        .route("/api/escrow/register", post(escrow_register))
        .route("/api/escrow/lock", post(escrow_lock))
        .route("/api/escrow/:id", get(escrow_get))
        .route("/api/escrow/:id/acknowledge", post(escrow_acknowledge))
        .route("/api/escrow/:id/dispute", post(escrow_dispute))
        .route("/api/escrow/:id/adjudicator", post(escrow_replace_adjudicator))
        .route("/api/escrow/:id/ruling", post(escrow_ruling))
        .with_state(app)
        .layer(tower_http::trace::TraceLayer::new_for_http());

    let addr = format!("0.0.0.0:{}", cfg.port);
    tracing::info!(origin = %cfg.origin, %addr, "paymaster listening");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

async fn index(State(app): State<App>) -> Html<String> {
    Html(
        include_str!("../static/index.html")
            .replace("{{BROKER}}", &app.cfg.broker)
            .replace("{{ORIGIN}}", &app.cfg.origin)
            .replace("{{CURRENCY}}", &app.cfg.currency)
            .replace("{{INDEX}}", app.cfg.index_origin.trim_end_matches('/'))
            .replace("{{JUDGE}}", app.cfg.judge_origin.trim_end_matches('/')),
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
        Ok(v) if v.identity.grantee == v.identity.email => {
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

    // Grants I signed, grouped by the agent that holds them: standing `pay:`
    // budgets and per-agreement `contract:` caps.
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

    // Agreements I am a party to (as an account), with the money that moved.
    let escrows = app.db.with(|c| escrow::for_party(c, &identity)).unwrap_or_default();
    let agreements: Vec<_> = escrows
        .iter()
        .map(|e| {
            let (role, my_agent, their_agent, counterparty) = match (e.payer_account == identity, e.payee_account == identity) {
                (true, true) => ("both", &e.payer, &e.payee, identity.clone()),
                (true, false) => ("payer", &e.payer, &e.payee, e.payee_account.clone()),
                (false, true) => ("payee", &e.payee, &e.payer, e.payer_account.clone()),
                // Matched on the acting identity only (legacy rows): treat as payer's side.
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
            let mut links = json!({ "index": format!("{}/v1/agreements/{}", app.cfg.index_origin.trim_end_matches('/'), e.id) });
            if e.state == "disputed" || e.outcome.as_deref().map(|o| o.starts_with("ruled")).unwrap_or(false) {
                links["judge_case"] = json!(format!("{}/api/cases/{}", app.cfg.judge_origin.trim_end_matches('/'), e.id));
            }
            json!({
                "id": e.id, "state": e.state, "role": role, "counterparty": counterparty,
                "my_agent": my_agent, "their_agent": their_agent, "adjudicator": e.adjudicator,
                "price": fm(e.price_minor),
                "fees": { "paymaster": fm(e.paymaster_fee_minor), "adjudicator": fm(e.adjudicator_fee_minor) },
                "contribution": { "amount": fm(e.contribution_minor), "recipient": e.contribution_recipient },
                "currency": e.currency, "locked_at": e.locked_at, "settled_at": e.settled_at, "outcome": e.outcome,
                "money": money, "links": links,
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
    // "charge"` — a card at escrow lock). The page renders the list, so a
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
        "funding": { "sources": sources, "test_credit_enabled": app.cfg.test_credit },
        "ledger": ledger,
        "agents": agents,
        "agreements": agreements,
        "receipts": receipts,
        // Previous shape, kept one release for old pages/scripts.
        "escrows": escrows.iter().map(escrow::view).collect::<Vec<_>>(),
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

fn escrow_status(e: &escrow::EscrowError) -> StatusCode {
    match e.error {
        "verification_failed" | "revoked" => StatusCode::UNAUTHORIZED,
        "no_grant" | "cap_exceeded" | "not_payer" | "not_party" | "not_adjudicator" | "payee_bundle_invalid" | "counterparty_not_allowed" | "duration_exceeded" => StatusCode::FORBIDDEN,
        "insufficient_funds" => StatusCode::PAYMENT_REQUIRED,
        "reputation_below_minimum" => StatusCode::FORBIDDEN,
        "reputation_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        "not_found" => StatusCode::NOT_FOUND,
        "already_locked" | "bad_state" => StatusCode::CONFLICT,
        "bad_request" | "unsupported_currency" | "wrong_paymaster" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// An acceptor registers the account its earnings belong to, by presenting a
/// contract grant once. The grant's GRANTOR is that account — signed by the
/// human, so an agent cannot redirect its own human's earnings, which it could
/// if the acceptance object simply declared an account.
///
/// Needed because the lock no longer carries the payee's credential: the chain
/// proves who accepted, but not which account is theirs.
async fn escrow_register(State(app): State<App>, Json(req): Json<escrow::RegisterRequest>) -> Response {
    match escrow::register(&app.verify, &app.db, req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
    }
}

async fn escrow_lock(State(app): State<App>, Json(req): Json<escrow::LockRequest>) -> Response {
    match escrow::lock(&app.verify, &app.db, app.publisher.as_ref(), &app.reputation, &app.cfg.origin, &app.cfg.currency, app.reader.as_ref(), req).await {
        Ok(e) => Json(json!({ "lock": escrow::view(&e) })).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
    }
}

async fn escrow_get(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    match app.db.with(|c| escrow::get(c, &id)) {
        Ok(Some(e)) => Json(escrow::view(&e)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Deserialize)]
struct PresentationBody {
    presentation: String,
}

async fn escrow_acknowledge(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>, Json(b): Json<PresentationBody>) -> Response {
    match escrow::acknowledge(&app.verify, &app.db, app.publisher.as_ref(), &id, &b.presentation).await {
        Ok(e) => Json(escrow::view(&e)).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
    }
}

/// Swap in an adjudicator both parties nominated, once the original's ruling
/// window has lapsed. The agreement of BOTH is what stops either side shopping
/// for a friendlier judge.
async fn escrow_replace_adjudicator(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>, Json(req): Json<serde_json::Value>) -> Response {
    let presentation = req.get("presentation").and_then(|v| v.as_str()).unwrap_or_default();
    match escrow::replace_adjudicator(&app.verify, &app.db, app.publisher.as_ref(), app.reader.as_ref(), &id, presentation).await {
        Ok(e) => Json(json!({ "escrow": escrow::view(&e) })).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
    }
}

async fn escrow_dispute(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>, Json(b): Json<PresentationBody>) -> Response {
    match escrow::dispute(&app.verify, &app.db, app.reader.as_ref(), &id, &b.presentation).await {
        Ok((e, sealed)) => Json(json!({ "escrow": escrow::view(&e), "sealed_terms": sealed })).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
    }
}

async fn escrow_ruling(State(app): State<App>, axum::extract::Path(id): axum::extract::Path<String>, Json(req): Json<escrow::RulingRequest>) -> Response {
    match escrow::ruling(&app.verify, &app.db, app.publisher.as_ref(), &app.cfg.origin, &id, req).await {
        Ok(e) => Json(escrow::view(&e)).into_response(),
        Err(e) => (escrow_status(&e), Json(e)).into_response(),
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
