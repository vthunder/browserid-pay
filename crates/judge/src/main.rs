//! browserid-pay adjudicator (judge.dsp.fyi).
//!
//! An AI judge with its own record identity. Nobody signs in to it. It is
//! sent sealed material (the terms, an opened delivery), which proves itself
//! by hashing to a commitment on the record, and it is told which agreement
//! to look at. Everything it then acts on it reads from the record: it
//! writes `opened` when a dispute can be heard, rules with Claude when the
//! other party has answered or the response window has passed, writes the
//! ruling under its own name, attests the outcome on both parties, and tells
//! the paymaster to look. A ruling says in public only who won; its reasons
//! and amounts are sealed to the parties and the paymaster (`chain::ruling`).

mod cases;
mod config;
mod llm;
mod paymaster;
mod record;

use anyhow::Context;
use async_trait::async_trait;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use cases::Cases;
use chain::{seal, ChainReader, ChainWriter, Identity, ObjectView, ProvisionSpec, WriteSpec};
use config::Config;
use llm::{CaseFile, Ruler};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The largest `/api/material` request body taken.
const MATERIAL_MAX_BYTES: usize = 1024 * 1024;
/// How much of one opened content the model is given.
const MODEL_CONTENT_MAX: usize = 32_000;
/// A write of this service's own that has not shown up on the record after
/// this long (this service's clock) is posted again.
const REPOST_AFTER_SECS: i64 = 600;
/// How often the timer rechecks open cases.
const TICK_SECS: u64 = 15;
/// The timer retries paymaster setup every this many ticks.
const SETUP_EVERY_TICKS: u64 = 20;
/// How many timer ticks a ruled case keeps trying to tell its paymaster.
const TELL_TRIES: i64 = 240;

/// What the adjudicator does in its own name: write to the record, and sign
/// in to a paymaster. Behind a trait so tests can stand in for the
/// provisioned identity.
#[async_trait]
pub trait Actor: Send + Sync {
    /// Its record identity, once provisioned.
    async fn me(&self) -> Option<String>;
    /// Post one entry to the record as itself; returns the submission id.
    async fn post(&self, spec: WriteSpec) -> anyhow::Result<String>;
    /// A presentation for `origin` in which it acts as itself.
    async fn sign_in(&self, origin: &str) -> anyhow::Result<String>;
}

struct Provisioned {
    identity: Arc<Identity>,
    writer: Arc<dyn ChainWriter>,
    chain_audience: String,
}

#[async_trait]
impl Actor for Provisioned {
    async fn me(&self) -> Option<String> {
        self.identity.email().await
    }
    async fn post(&self, spec: WriteSpec) -> anyhow::Result<String> {
        let wire = self.identity.sign_write(&self.chain_audience, &spec).await?;
        self.writer.submit(wire).await
    }
    async fn sign_in(&self, origin: &str) -> anyhow::Result<String> {
        self.identity.presentation_for(origin).await
    }
}

#[derive(Clone)]
pub struct App {
    cfg: Arc<Config>,
    cases: Cases,
    seal: Arc<seal::SealKey>,
    identity: Arc<Identity>,
    reader: Arc<dyn ChainReader>,
    writer: Arc<dyn ChainWriter>,
    actor: Arc<dyn Actor>,
    ruler: Arc<dyn Ruler>,
    http: reqwest::Client,
    /// Agreements being ruled on right now, so two looks do not rule twice.
    ruling_now: Arc<Mutex<HashSet<String>>>,
    /// Paymaster origins where this adjudicator's account is set up to be paid.
    set_up_at: Arc<Mutex<HashSet<String>>>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,tower_http=info".into()))
        .init();
    let cfg = Config::from_env();
    if cfg.dev {
        tracing::warn!("JUDGE_DEV=1: dev switches allowed (JUDGE_SUBMIT_URL, JUDGE_FAKE_RULING) — never in production");
    }
    let data = PathBuf::from(&cfg.data_dir);
    std::fs::create_dir_all(&data)?;
    let cases = Cases::open(data.join("cases.db").to_str().unwrap())?;
    let seal = seal::SealKey::load_or_create(&data.join("judge-seal-key.json"))?;
    let identity = Arc::new(Identity::new(data.join("judge-credential.json")));
    // Writes go through the daemon (it holds the repo's TurboDA credentials and
    // refreshes issuer DNSSEC evidence ahead of the write). `JUDGE_SUBMIT_URL`
    // points a dev build at a stub daemon's submit route.
    let writer: Arc<dyn ChainWriter> = match std::env::var("JUDGE_SUBMIT_URL") {
        Ok(url) if cfg.dev => Arc::new(chain::DaemonWriter::at_url(&url)),
        _ => Arc::new(chain::DaemonWriter::new(&cfg.daemon, &cfg.chain_audience)),
    };
    let ruler: Arc<dyn Ruler> = match std::env::var("JUDGE_FAKE_RULING") {
        Ok(j) if cfg.dev => {
            tracing::warn!("JUDGE_FAKE_RULING set: rulings are canned (dev only)");
            Arc::new(llm::StaticRuler(serde_json::from_str(&j).expect("JUDGE_FAKE_RULING must be JSON")))
        }
        _ => Arc::new(llm::ClaudeRuler::new(cfg.anthropic_api_key.clone(), cfg.anthropic_model.clone())),
    };
    let app = App {
        cfg: Arc::new(cfg.clone()),
        cases,
        seal: Arc::new(seal),
        identity: identity.clone(),
        reader: Arc::new(chain::DaemonReader::new(&cfg.daemon, &cfg.chain_audience)),
        writer: writer.clone(),
        actor: Arc::new(Provisioned { identity: identity.clone(), writer, chain_audience: cfg.chain_audience.clone() }),
        ruler,
        http: reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(20)).build()?,
        ruling_now: Default::default(),
        set_up_at: Default::default(),
    };

    // Identity: load, or provision in the background (prints the approval URL).
    let boot = app.clone();
    tokio::spawn(async move {
        let loaded = boot.identity.load().await;
        // A stored credential for the OLD ledger loads fine and then writes
        // nothing; re-provision rather than come up healthy and silent.
        let loaded = match loaded {
            Ok(true) if !boot.identity.has_audience(&boot.cfg.chain_audience).await => {
                tracing::warn!(
                    audience = %boot.cfg.chain_audience,
                    "stored credential holds no warrant for this ledger — re-provisioning"
                );
                Ok(false)
            }
            other => other,
        };
        match loaded {
            Ok(true) => {}
            Ok(false) => {
                if let Err(e) = boot.identity.provision(&boot.cfg.broker, &provision_spec(&boot.cfg)).await {
                    tracing::error!("provisioning failed: {e:#}");
                    boot.identity.state.lock().await.error = Some(e.to_string());
                    return;
                }
            }
            Err(e) => {
                tracing::error!("loading identity: {e:#}");
                boot.identity.state.lock().await.error = Some(e.to_string());
                return;
            }
        }
        if let Err(e) = ensure_listing(&boot).await {
            tracing::error!("provider listing: {e:#}");
        }
        paymaster::set_up_everywhere(&boot).await;
    });

    // The timer: recheck this service's own open cases, follow up rulings
    // the paymaster has not been told about, and retry paymaster setup.
    let timer = app.clone();
    tokio::spawn(async move {
        let mut n: u64 = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(TICK_SECS)).await;
            n += 1;
            tick(&timer).await;
            if n % SETUP_EVERY_TICKS == 0 {
                paymaster::set_up_everywhere(&timer).await;
            }
        }
    });

    let addr = format!("0.0.0.0:{}", cfg.port);
    tracing::info!(origin = %cfg.origin, %addr, "judge listening");
    axum::serve(tokio::net::TcpListener::bind(&addr).await?, router(app)).await?;
    Ok(())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(|| async { "ok" }))
        .route("/.well-known/adjudicator", get(well_known))
        .route("/api/setup", get(api_setup))
        .route("/api/material", post(api_material).layer(DefaultBodyLimit::max(MATERIAL_MAX_BYTES)))
        .route("/api/look", post(api_look))
        .with_state(app)
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

/// What the judge asks the approver for: its own delegated identity (handle
/// `judge`), a record warrant for its listing, its entries under agreements
/// and its attestations, and a sign-in at each paymaster it is paid at.
fn provision_spec(cfg: &Config) -> ProvisionSpec {
    let mut grants = vec![browserid_agent::GrantRequest {
        audience: cfg.chain_audience.clone(),
        scopes: vec![
            "action:post".into(),
            "path:/agreements/**".into(),
            "path:/providers/adjudicators/**".into(),
            "path:/u/*/attestations/**".into(),
        ],
    }];
    for c in &cfg.paymasters {
        grants.push(browserid_agent::GrantRequest { audience: c.clone(), scopes: vec!["login".into()] });
    }
    ProvisionSpec {
        handle: cfg.handle.clone(),
        label: "browserid-pay adjudicator".into(),
        message: "The AI adjudicator for browserid-pay agreements: it posts rulings to the dsp.fyi database and signs in to the paymaster to be paid its fee. Name it (the handle it asks for is `judge`) and pick which of your identities delegates; it acts as its own identity, attributed to you.".into(),
        grants,
    }
}

/// Ensure `/providers/adjudicators/<identity>/listing` (provider.v1) is on chain and current.
async fn ensure_listing(app: &App) -> anyhow::Result<()> {
    let Some(me) = app.identity.email().await else { return Ok(()) };
    chain::ensure_listing(&app.identity, app.reader.as_ref(), app.writer.as_ref(), &app.cfg.chain_audience, "adjudicators", &listing(app, &me)).await
}

/// The listing document: on the record, and at `/.well-known/adjudicator`.
fn listing(app: &App, me: &str) -> Value {
    json!({
        "v": 1,
        "identity": me,
        "origin": app.cfg.origin,
        "price": { "amount": app.cfg.price_amount, "currency": app.cfg.price_currency },
        "sealing_key": app.seal.public_b64(),
        "sealing_scheme": seal::SCHEME,
        "response_window_secs": app.cfg.response_window_secs,
        "conformance": "browserid-pay-adjudicator-v2",
    })
}

async fn index(State(app): State<App>) -> Html<String> {
    let me = app.actor.me().await.unwrap_or_else(|| "(not yet provisioned)".into());
    let (total, ruled) = app.cases.count().unwrap_or((0, 0));
    Html(
        include_str!("../static/index.html")
            .replace("{{IDENTITY}}", &me)
            .replace("{{PRICE}}", &format!("{} {}", app.cfg.price_amount, app.cfg.price_currency))
            .replace("{{SEAL}}", &app.seal.public_b64())
            .replace("{{WINDOW}}", &app.cfg.response_window_secs.to_string())
            .replace("{{CASES}}", &total.to_string())
            .replace("{{RULED}}", &ruled.to_string()),
    )
}

async fn well_known(State(app): State<App>) -> Response {
    match app.actor.me().await {
        Some(me) => Json(listing(&app, &me)).into_response(),
        None => refuse(StatusCode::SERVICE_UNAVAILABLE, "not_provisioned", "this adjudicator has no identity yet"),
    }
}

async fn api_setup(State(app): State<App>) -> Json<chain::SetupState> {
    Json(app.identity.state.lock().await.clone())
}

fn refuse(code: StatusCode, error: &str, detail: impl Into<String>) -> Response {
    (code, Json(json!({ "error": error, "detail": detail.into() }))).into_response()
}

#[derive(Deserialize)]
struct MaterialBody {
    agreement: String,
    sealed: String,
}

/// `sha256:` + hex over an opened content: a string is hashed as-is, JSON
/// as its canonical form — exactly how the SDK commits at delivery.
fn content_commitment(content: &Value) -> String {
    use sha2::{Digest, Sha256};
    let bytes = match content {
        Value::String(s) => s.clone(),
        other => chain::terms::canonical(other),
    };
    format!("sha256:{}", hex::encode(Sha256::digest(bytes.as_bytes())))
}

/// The two-part commitment over the terms (agreement-v1, "Terms").
pub fn commitment(terms: &Value) -> String {
    chain::terms::commitment(terms)
}

/// Sealed material for an agreement: its terms, or a content somebody is
/// opening. Who sends it does not matter and is not asked. It is kept only
/// if its hash is on the record: terms must hash to the proposal's
/// commitment, a content to the commitment on a delivery or handoff entry of
/// either party. Then the adjudicator looks at the agreement, which may open
/// the case; a ruling is left to `/api/look` and the timer, so that a party
/// opening several contents is not ruled on after the first.
async fn api_material(State(app): State<App>, Json(body): Json<MaterialBody>) -> Response {
    let id = body.agreement.trim().to_string();
    if !chain::agreement::valid_id(&id) {
        return refuse(StatusCode::BAD_REQUEST, "bad_request", "agreement is not an agreement id");
    }
    let plain: Value = match app.seal.unseal(&body.sealed).and_then(|b| Ok(serde_json::from_slice(&b)?)) {
        Ok(v) => v,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, "bad_request", format!("sealed: {e}")),
    };
    let (terms, content) = (plain.get("terms"), plain.get("content"));
    if terms.is_some() == content.is_some() {
        return refuse(StatusCode::BAD_REQUEST, "bad_request", "the sealed JSON must be { terms } or { content }");
    }
    let Some(me) = app.actor.me().await else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_provisioned", "this adjudicator has no identity yet");
    };
    let unreadable = |e: anyhow::Error| refuse(StatusCode::BAD_GATEWAY, "record_unavailable", format!("{e:#}"));
    let agreement = match record::read(app.reader.as_ref(), &id).await {
        Ok(Some(a)) => a,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "no_agreement", "no proposal for this agreement on the record"),
        Err(e) => return unreadable(e),
    };
    if agreement.adjudicator != me {
        return refuse(StatusCode::FORBIDDEN, "wrong_adjudicator", format!("this agreement names {}; I am {me}", agreement.adjudicator));
    }
    let no_match = || (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "error": "no_match" }))).into_response();
    let ruled = matches!(app.cases.get(&id), Ok(Some(c)) if c.state == "ruled");
    let matched: Vec<String> = if let Some(terms) = terms {
        // A public proposal has no commitment: its terms are on the record.
        if agreement.public() || agreement.proposal["commitment"].as_str() != Some(commitment(terms).as_str()) {
            return no_match();
        }
        if !ruled {
            if let Err(e) = app.cases.keep_terms(&id, terms) {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string());
            }
        }
        vec!["terms".into()]
    } else {
        let content = content.expect("one of the two is present");
        let hash = content_commitment(content);
        let through = match app.reader.now().await {
            Ok(t) => t,
            Err(e) => return unreadable(e),
        };
        let evidence = match record::evidence(app.reader.as_ref(), &id, &agreement, through).await {
            Ok(v) => v,
            Err(e) => return unreadable(e),
        };
        let ids: Vec<String> = record::openable(&evidence).filter(|(_, c)| *c == hash).map(|(o, _)| o.id.clone()).collect();
        if ids.is_empty() {
            return no_match();
        }
        if !ruled {
            if let Err(e) = app.cases.keep_material(&id, &hash, content, &ids) {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string());
            }
        }
        ids
    };
    // The material is kept whatever the look finds; a record that cannot be
    // read just now is looked at again on the next call.
    let state = match look(&app, &id).await {
        Ok(l) => l.state,
        Err(e) => {
            tracing::warn!(agreement = %id, "look after material: {e:#}");
            app.cases.get(&id).ok().flatten().map_or("none", |c| c.reported())
        }
    };
    Json(json!({ "matched": matched, "state": state })).into_response()
}

#[derive(Deserialize)]
struct LookBody {
    agreement: String,
}

/// Told to look at an agreement. The call carries no authority: what happens
/// next is decided by what the record holds, so anyone may send it and
/// sending it twice is harmless. A ruling that has come due is made in the
/// background; the answer does not wait for the model.
async fn api_look(State(app): State<App>, Json(body): Json<LookBody>) -> Response {
    let id = body.agreement.trim().to_string();
    if !chain::agreement::valid_id(&id) {
        return refuse(StatusCode::BAD_REQUEST, "bad_request", "agreement is not an agreement id");
    }
    match look(&app, &id).await {
        Ok(l) => {
            if let Some(due) = l.due {
                let bg = app.clone();
                let bid = id.clone();
                tokio::spawn(async move { rule(&bg, &bid, due).await });
            }
            Json(json!({ "state": l.state })).into_response()
        }
        Err(e) => refuse(StatusCode::BAD_GATEWAY, "record_unavailable", format!("{e:#}")),
    }
}

/// What one look at an agreement found.
struct Look {
    /// `none` | `waiting` | `open` | `ruled`.
    state: &'static str,
    /// Set when the case is open and a ruling has come due.
    due: Option<Due>,
}

/// An open case that is due a ruling, as read from the record.
struct Due {
    agreement: record::Agreement,
    terms: Value,
    /// Both parties' evidence, in the record's order.
    evidence: Vec<ObjectView>,
    disputed_by: String,
    dispute_note: Option<String>,
    /// The other party's `response` entry, when there is one.
    response: Option<ObjectView>,
    /// The record's time the evidence was read through.
    through: i64,
    /// v2: the record's time of the paymaster's `approved`, where the
    /// deal's clock starts.
    approved_at: Option<i64>,
}

/// Look at one agreement on the record.
///
/// OPENS the case, by writing `opened { v, id, window_secs }`, when the
/// proposal and acceptance have landed and name this adjudicator, one of the
/// two parties has a landed `dispute` entry, the named paymaster's
/// `committed` (v1) or `approved` (v2) has landed, and it holds terms that
/// hash to the proposal's commitment (a public proposal carries its own).
///
/// Reports a ruling DUE when its `opened` entry has landed and either the
/// other party's `response` has landed or the record's time is past
/// `opened.time + window_secs`. Both times are the record's; this service's
/// clock decides nothing here.
async fn look(app: &App, id: &str) -> anyhow::Result<Look> {
    let row = app.cases.get(id)?;
    let resting = row.as_ref().map_or("none", |c| c.reported());
    let rest = |state: &'static str| -> anyhow::Result<Look> { Ok(Look { state, due: None }) };
    if resting == "ruled" {
        return rest("ruled");
    }
    let me = app.actor.me().await.context("this adjudicator has no identity yet")?;
    let reader = app.reader.as_ref();
    let Some(agreement) = record::read(reader, id).await? else { return rest(resting) };
    if agreement.adjudicator != me {
        // Not this adjudicator's to hear (any more: it may have been replaced).
        app.cases.set_aside(id)?;
        return rest("none");
    }
    if !agreement.accepted {
        return rest(resting);
    }
    // The record's time first, then the evidence: everything the record had
    // up to `through` is then in what was read.
    let through = reader.now().await.context("the record's time")?;
    let evidence = record::evidence(reader, id, &agreement, through).await?;
    let Some(dispute) = record::case_dispute(reader, id, &agreement, &evidence).await? else { return rest(resting) };
    let terms = if agreement.public() {
        agreement.proposal["terms"].clone()
    } else {
        match row.as_ref().and_then(|c| c.terms.clone()) {
            Some(t) => t,
            None => return rest(resting),
        }
    };

    let opened = chain::agreement::read_entry(reader, id, &me, "opened").await?.filter(|o| o.value["id"].as_str() == Some(id));
    let Some(opened) = opened else {
        // Not on the record, not even pending: post it, unless it was posted
        // a moment ago and has simply not shown up yet.
        let posted = row.as_ref().and_then(|c| c.opened_posted_at);
        let mut posted_now = None;
        if posted.map_or(true, |t| cases::now() - t > REPOST_AFTER_SECS) {
            let payload = json!({ "v": 1, "id": id, "window_secs": app.cfg.response_window_secs });
            app.actor
                .post(WriteSpec { path: chain::agreement::writer_path(id, &me), id: "opened".into(), schema: "agreement.opened.v1".into(), payload: serde_json::to_vec(&payload)? })
                .await
                .context("posting opened")?;
            posted_now = Some(cases::now());
            tracing::info!(agreement = %id, "case opened");
        }
        app.cases.opened(id, &terms, &agreement.paymaster, posted_now)?;
        return rest("open");
    };
    if row.as_ref().map_or(true, |c| c.state != "open") {
        app.cases.opened(id, &terms, &agreement.paymaster, None)?;
    }
    // The window starts at the entry's own time on the record, so there is
    // no window until the entry has landed.
    let Some(opened_time) = opened.time.filter(|_| opened.confirmed) else { return rest("open") };
    // Fail closed: an `opened` entry without a window gives no deadline.
    let window = opened.value["window_secs"].as_i64().context("my opened entry carries no window_secs")?;
    let response = record::first(&evidence, "response", Some(agreement.other_party(&dispute.creator))).cloned();
    if response.is_none() && through <= opened_time + window {
        return rest("open");
    }
    // A ruling that failed is not tried again at once.
    if row.as_ref().is_some_and(|c| c.failures > 0 && cases::now() < c.retry_at) {
        return rest("open");
    }
    let approved_at = if agreement.v2() { record::approved(reader, id, &agreement).await?.and_then(|o| o.time) } else { None };
    let due = Due {
        approved_at,
        disputed_by: dispute.creator.clone(),
        dispute_note: chain::note::read(&dispute.value, id, &terms).map(|n| n.chars().take(2000).collect()),
        agreement,
        terms,
        evidence,
        response,
        through,
    };
    Ok(Look { state: "open", due: Some(due) })
}

/// The timer's pass over this service's own table: look again at each open
/// case and rule on those that have come due, then follow up rulings whose
/// paymaster has not been told.
pub async fn tick(app: &App) {
    for id in app.cases.open_ids().unwrap_or_default() {
        match look(app, &id).await {
            Ok(Look { due: Some(due), .. }) => rule(app, &id, due).await,
            Ok(_) => {}
            Err(e) => tracing::warn!(agreement = %id, "recheck: {e:#}"),
        }
    }
    for case in app.cases.untold(TELL_TRIES).unwrap_or_default() {
        if let Err(e) = follow_up_ruling(app, &case.id).await {
            tracing::warn!(agreement = %case.id, "after the ruling: {e:#}");
        }
    }
}

/// `payer` | `payee` | `party` (a proposal that names no roles) for an identity.
fn party_role<'a>(proposal: &'a serde_json::Value, who: &str) -> &'a str {
    if proposal["roles"]["payer"].as_str() == Some(who) {
        "payer"
    } else if proposal["roles"]["payee"].as_str() == Some(who) {
        "payee"
    } else {
        "party"
    }
}

/// Rule on a case that has come due. One ruling at a time per agreement; a
/// failure is kept on the case and tried again later.
async fn rule(app: &App, id: &str, due: Due) {
    if !app.ruling_now.lock().unwrap().insert(id.to_string()) {
        return;
    }
    let result = rule_inner(app, id, due).await;
    app.ruling_now.lock().unwrap().remove(id);
    if let Err(e) = result {
        tracing::error!(agreement = %id, "ruling failed: {e:#}");
        let _ = app.cases.failed(id, &format!("{e:#}"));
    }
}

async fn rule_inner(app: &App, id: &str, due: Due) -> anyhow::Result<()> {
    let case = app.cases.get(id)?.context("case vanished")?;
    if case.state != "open" {
        return Ok(());
    }
    let me = app.actor.me().await.context("no identity to post the ruling as")?;

    // What was opened: each landed delivery or handoff whose commitment is
    // the hash of a content this adjudicator was sent. A commitment with no
    // such content was opened by nobody; it is simply not in the list.
    let material = app.cases.material(id)?;
    let mut opened = Vec::new();
    let mut opened_hashes: Vec<String> = Vec::new();
    for (entry, committed) in record::openable(&due.evidence) {
        let Some(m) = material.iter().find(|m| m.hash == committed) else { continue };
        let text = serde_json::to_string(&m.content).unwrap_or_default();
        // Capped so one content cannot crowd out the rest of the case.
        let content = if text.len() > MODEL_CONTENT_MAX { Value::String(text.chars().take(MODEL_CONTENT_MAX).collect()) } else { m.content.clone() };
        opened.push(json!({ "evidence_id": entry.id, "by": entry.creator, "commitment": committed, "matched": true, "content": content }));
        if !opened_hashes.iter().any(|h| h == committed) {
            opened_hashes.push(committed.to_string());
        }
    }
    let other = due.agreement.other_party(&due.disputed_by).to_string();
    let other_opened_its_own = opened.iter().any(|o| o["by"].as_str() == Some(other.as_str()));

    // The ruling entry: kept as soon as the model has ruled and the ruling
    // is sealed, so that a write that fails is retried with the same entry.
    // What is kept is what goes on the record: the reasons and amounts are
    // in it only sealed.
    // A public agreement's ruling is written in the clear (`v: 1`): its
    // terms are on the record already, so there is nothing to seal it from.
    let public = due.agreement.public();
    let entry = match case.ruling.clone().filter(|v| chain::ruling::is_sealed(v) != public) {
        Some(v) => v,
        // Nothing kept, or a ruling kept in the clear by a build from before
        // rulings were sealed and never posted: rule (again), sealed.
        None => {
            // The paymaster has to be able to read what to send where: no
            // sealing key in its listing, no ruling (tried again later).
            let paymaster_key = record::paymaster_sealing_key(app.reader.as_ref(), &due.agreement.paymaster)
                .await?
                .with_context(|| format!("{} lists no sealing key, so a ruling cannot be sealed to it", due.agreement.paymaster))?;
            // Evidence goes to the model in the record's ORDER. `block` gives
            // the order and nothing else; `time` is when the record included
            // the entry, the only time here no party controls and what a
            // deadline is compared with. An entry that has not landed has
            // neither and goes last, flagged.
            let file = CaseFile {
                contract_id: id.to_string(),
                terms: due.terms.clone(),
                proposal: due.agreement.proposal.clone(),
                evidence: due
                    .evidence
                    .iter()
                    .map(|o| json!({ "id": o.id, "by": o.creator, "confirmed": o.confirmed, "block": o.block, "time": o.time, "object": chain::note::opened(&o.value, id, &due.terms) }))
                    .collect(),
                dispute_note: due.dispute_note.clone(),
                disputed_by: due.disputed_by.clone(),
                response: due.response.as_ref().map(|r| json!({ "by": r.creator, "note": chain::note::read(&r.value, id, &due.terms), "time": r.time })),
                opened,
                window_expired: due.response.is_none(),
                approved_at: due.approved_at,
            };
            let raw = app.ruler.rule(&file).await?;
            let ruling = llm::validate(&raw, id, &due.terms)?;
            // The sealed plaintext: the validated ruling and a salt, so the
            // commitment on the record cannot be guessed at.
            let mut plain = serde_json::to_value(&ruling)?;
            let mut salt = [0u8; 32];
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut salt);
            plain["salt"] = json!(base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, salt));
            // The parties' copy is sealed to a key derived from the private
            // terms both hold. A public proposal's terms are on the record,
            // so nothing derived from them is private: it gets no such copy.
            let considered = json!({ "through": due.through, "opened": opened_hashes });
            let v = if public {
                chain::ruling::clear(&plain, &considered)
            } else {
                let parties = chain::ruling::parties_key(id, &due.terms);
                chain::ruling::compose(&plain, &considered, parties.as_ref(), &paymaster_key)?
            };
            app.cases.keep_ruling(id, &v)?;
            v
        }
    };
    let outcome = entry["outcome"].as_str().context("the kept ruling has no outcome")?.to_string();

    // 1. The ruling on the record, under the adjudicator's own name.
    let sub = app.actor.post(ruling_spec(id, &me, &entry)?).await.context("posting the ruling")?;
    app.cases.ruled(id, &sub)?;
    tracing::info!(agreement = %id, %outcome, "ruled");

    // 2. Attestations on both parties: the public outcome, and whether the
    //    disputed party answered and opened what it committed to. Nothing
    //    from the sealed part (no share of the price, no findings).
    let responded = due.response.is_some();
    for p in [&due.agreement.proposer, &due.agreement.acceptor] {
        let role = party_role(&due.agreement.proposal, p);
        let value = json!({
            "contract": id, "outcome": outcome, "role": role,
            "disputed_by": due.disputed_by,
            "responded": if p != &due.disputed_by { responded } else { true },
            "reveals_matched": if p != &due.disputed_by { other_opened_its_own } else { true },
        });
        let payload = json!({ "subject": p, "type": "agreement:ruled", "value": value, "issued_at": cases::now(), "expires": null, "issuer": me });
        let spec = WriteSpec { path: format!("/u/{me}/attestations/{p}/"), id: "agreement:ruled".into(), schema: "attestation.v1".into(), payload: serde_json::to_vec(&payload)? };
        if let Err(e) = app.actor.post(spec).await {
            tracing::warn!("attestation for {p} not submitted: {e:#}");
        }
    }

    // 3. Tell the paymaster to look. It honours only a ruling that has
    //    landed, so give the record a few seconds; past that the timer
    //    follows up.
    for _ in 0..5 {
        match follow_up_ruling(app, id).await {
            Ok(true) => break,
            Ok(false) => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
            Err(e) => {
                tracing::warn!(agreement = %id, "telling the paymaster (the timer will retry): {e:#}");
                break;
            }
        }
    }
    Ok(())
}

fn ruling_spec(id: &str, me: &str, ruling: &Value) -> anyhow::Result<WriteSpec> {
    Ok(WriteSpec { path: chain::agreement::writer_path(id, me), id: "ruling".into(), schema: "agreement.ruling.v1".into(), payload: serde_json::to_vec(ruling)? })
}

/// After a ruling was posted: once it has landed, tell the paymaster to
/// look. Returns whether the paymaster has now been told. A ruling that never
/// showed up on the record is posted again.
async fn follow_up_ruling(app: &App, id: &str) -> anyhow::Result<bool> {
    let case = app.cases.get(id)?.context("case vanished")?;
    if case.told_paymaster {
        return Ok(true);
    }
    let me = app.actor.me().await.context("no identity")?;
    match chain::agreement::read_entry(app.reader.as_ref(), id, &me, "ruling").await? {
        Some(o) if record::landed(&o) => {
            let identity = case.paymaster.as_deref().context("the case names no paymaster")?;
            paymaster::tell_to_look(app, identity, id).await?;
            app.cases.told_paymaster(id)?;
            Ok(true)
        }
        Some(_) => Ok(false),
        None => {
            // Only ever a sealed entry: a ruling kept in the clear by an
            // older build is not put on the record now.
            if let (Some(ruling), Some(at)) = (case.ruling.as_ref().filter(|r| chain::ruling::is_sealed(r)), case.ruling_posted_at) {
                if cases::now() - at > REPOST_AFTER_SECS {
                    let sub = app.actor.post(ruling_spec(id, &me, ruling)?).await.context("posting the ruling again")?;
                    app.cases.ruling_reposted(id, &sub)?;
                }
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests;
