//! browserid-pay indexer (index.dsp.fyi).
//!
//! An acceleration, never an authority (SBO Indexer spec): it polls the
//! daemon's confirmed reads, keeps a reverse index by identity, and answers
//! with results *plus the references* a client can re-fetch from the daemon
//! and verify itself.

mod chain;
mod index;
mod reputation;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chain::{Chain, Daemon, Obj, StateRoot};
use index::Index;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone)]
struct App {
    index: Index,
    daemon: String,
    repo: String,
    origin: String,
    signer: Arc<reputation::Signer>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,tower_http=info".into()))
        .init();
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let port: u16 = env("INDEX_PORT", "3400").parse()?;
    let daemon = env("DAEMON", "https://da.sandmill.org");
    // App 506 — mingo's chain, shared since 2026-09-18 (browserid-pay-4v59).
    // Spelled out rather than taken from `chain::DEFAULT_REPO`: the indexer does
    // not depend on that crate, and its own `chain` module would shadow it.
    let repo = env("REPO", "sbo+raw://avail:turing:506/");
    let origin = env("INDEX_ORIGIN", &format!("http://localhost:{port}"));
    let interval: u64 = env("POLL_SECS", "30").parse()?;
    let db_path = env("DATABASE_PATH", "indexer.db");
    let index = Index::open(&db_path)?;
    // The indexer's signing key (scorecards are signed so a consumer can hold
    // this indexer to its published view). Lives next to the database.
    let data_dir = std::env::var("INDEX_DATA_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::Path::new(&db_path).parent().map(|p| p.to_path_buf()).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::PathBuf::from("."))
    });
    let signer = Arc::new(reputation::Signer::load_or_create(&data_dir.join("indexer-key.json"))?);
    tracing::info!(key_id = %signer.key_id(), "scorecard signing key");

    let chain = Arc::new(Daemon::new(&daemon, &repo));
    tokio::spawn(poll_loop(chain, index.clone(), interval));

    let app = App { index, daemon: daemon.clone(), repo: repo.clone(), origin: origin.clone(), signer };
    let addr = format!("0.0.0.0:{port}");
    tracing::info!(%origin, %daemon, %repo, %addr, "indexer listening");
    axum::serve(tokio::net::TcpListener::bind(&addr).await?, router(app)).await?;
    Ok(())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/agreements", get(agreements))
        // A static segment wins over `:id`, and no agreement id is `recent`.
        .route("/v1/agreements/recent", get(recent))
        .route("/v1/agreements/:id", get(agreement))
        .route("/v1/agents", get(agents))
        .route("/v1/agents/directory", get(directory))
        .route("/v1/stats", get(stats))
        .route("/v1/attestations", get(attestations))
        .route("/v1/providers/:kind", get(providers))
        .route("/v1/contribution", get(contribution))
        .route("/v1/referencing", get(referencing))
        .route("/v1/inbox", get(inbox))
        .route("/v1/forum", get(forum_space))
        .route("/v1/reputation", get(reputation))
        .route("/v1/reputation/key", get(reputation_key))
        .with_state(app)
        .layer(tower_http::cors::CorsLayer::permissive())
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

/// One full rebuild from the daemon's confirmed reads. Returns the state
/// root the reads were taken against (read first, so results are never
/// newer than the root we advertise).
///
/// The record's time is read before anything else. Whatever is listed
/// afterwards includes every entry the record timed at or before it, so an
/// offer with no acceptance in the listing and an expiry before that time has
/// really lapsed.
pub async fn poll_once(chain: &dyn Chain, index: &Index) -> anyhow::Result<StateRoot> {
    let now = match chain.head().await {
        Ok(h) => h.time,
        Err(e) if chain::is_unknown_repo(&e) => return Err(e),
        Err(e) => {
            // Without the record's time nothing is judged expired and tenure
            // reads as zero; the rest of the index is still worth serving.
            tracing::warn!("could not read the record's time: {e:#}");
            None
        }
    };
    let mut root = chain.state_root().await?;
    root.time = now;
    let agreements = chain.list_prefix("/agreements/").await?;
    let providers = chain.list_prefix("/providers/").await?;
    let attestations = chain.list_schema("attestation.v1").await?;
    let sys = chain.list_prefix("/sys/").await?;
    let contribution = sys.iter().find(|o| o.path == "/sys/" && o.id == "contribution");
    // Everything carrying a `Related` header, for the reverse index. Read by
    // SCHEMA rather than path so this is not tied to the forum: posts are the
    // first things to reference agreements, not the only possible ones.
    // Forum objects are read ONCE and used twice: everything carrying a
    // `Related` header feeds the reverse index, and everything feeds the post
    // index that answers "is anyone talking to me, and is there work here?".
    let mut forum: Vec<Obj> = Vec::new();
    for schema in ["post.v1", "comment.v1"] {
        forum.extend(chain.list_schema(schema).await?);
    }
    let referencing: Vec<Obj> = forum.iter().filter(|o| !o.related.is_empty()).cloned().collect();
    index.rebuild_all(&agreements, &attestations, &providers, contribution, &referencing, &forum, &root)?;
    tracing::info!(block = root.block, time = ?root.time, agreements = agreements.len(), attestations = attestations.len(),
        providers = providers.len(), refs = referencing.len(), posts = forum.len(), "indexed");
    Ok(root)
}

async fn poll_loop(chain: Arc<Daemon>, index: Index, interval: u64) {
    loop {
        match poll_once(chain.as_ref(), &index).await {
            Ok(_) => {}
            Err(e) if chain::is_unknown_repo(&e) => tracing::warn!("daemon does not follow {} yet; retrying", chain.repo),
            Err(e) => tracing::warn!("poll failed: {e:#}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
    }
}

fn envelope(app: &App, results: Value, references: Value) -> Value {
    json!({
        "results": results,
        "references": references,
        "verify": { "daemon": app.daemon, "repo": app.repo, "object": format!("{}/v1/object?repo={}&path=<path>&id=<id>&proof=1", app.daemon, app.repo) },
        "state_root": app.index.meta("state_root").ok().flatten(),
        "indexed_at": app.index.meta("indexed_at").ok().flatten(),
        "indexer": app.origin,
    })
}

fn internal(e: anyhow::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response()
}

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
}

/// A page's envelope: the usual one plus `next`, the `before` that fetches
/// the page after this one (`null` on the last page).
fn paged(app: &App, results: Value, references: Value, next: Option<String>) -> Value {
    let mut body = envelope(app, results, references);
    body["next"] = json!(next);
    body
}

/// `before`, if given, as a cursor this indexer issued.
fn cursor(before: Option<&str>) -> Result<Option<index::Cursor>, Response> {
    match before.filter(|b| !b.is_empty()) {
        None => Ok(None),
        Some(b) => index::Cursor::parse(b).map(Some).ok_or_else(|| bad("before is not a cursor from a `next`")),
    }
}

#[derive(Deserialize)]
struct PartyQ {
    party: Option<String>,
    /// Keep only agreements where the party holds this role.
    role: Option<String>,
    /// Keep only these states: one, or several separated by commas.
    status: Option<String>,
    /// Keep only agreements whose latest entry is at or after this block.
    since_block: Option<u64>,
    limit: Option<u32>,
    before: Option<String>,
}

/// Agreements an identity takes part in, newest proposal first. Without
/// `limit` or `before` it is all of them in one answer, as it always was;
/// with either it is a page, and the answer carries `next`.
async fn agreements(State(app): State<App>, Query(q): Query<PartyQ>) -> Response {
    let Some(party) = q.party.filter(|p| !p.is_empty()) else {
        return bad("party (an identity) is required");
    };
    let role = q.role.as_deref().filter(|r| !r.is_empty());
    if role.is_some_and(|r| !index::ROLES.contains(&r)) {
        return bad("role must be one of proposer, acceptor, payer, payee, adjudicator, paymaster, grantor");
    }
    let states: Vec<String> = q.status.as_deref().unwrap_or("").split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    if states.iter().any(|s| !index::STATES.contains(&s.as_str())) {
        return bad(&format!("status must be one or more of {}", index::STATES.join(", ")));
    }
    let before = match cursor(q.before.as_deref()) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let is_paged = q.limit.is_some() || before.is_some();
    let query = index::AgreementQuery {
        party: Some(&party),
        role,
        states,
        since_block: q.since_block,
        before,
        limit: is_paged.then(|| q.limit.unwrap_or(index::DEFAULT_PAGE)),
        order: index::AgreementOrder::Proposal,
    };
    match app.index.agreements_page(&query) {
        Ok(page) => {
            let rows: Vec<&index::Agreement> = page.rows.iter().map(|l| &l.agreement).collect();
            let refs: Vec<_> = rows.iter().flat_map(|a| a.references.clone()).collect();
            if is_paged {
                Json(paged(&app, json!(rows), json!(refs), page.next)).into_response()
            } else {
                Json(envelope(&app, json!(rows), json!(refs))).into_response()
            }
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct PageQ {
    limit: Option<u32>,
    before: Option<String>,
    /// Directory only: a substring to look for.
    q: Option<String>,
}

/// Everyone's agreements, by the record position of their latest entry,
/// newest first. Each row is the agreement row (nothing in it is sealed: the
/// index never holds terms) plus `last_block` and `last_time`.
async fn recent(State(app): State<App>, Query(q): Query<PageQ>) -> Response {
    let before = match cursor(q.before.as_deref()) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let query = index::AgreementQuery {
        before,
        limit: Some(q.limit.unwrap_or(index::DEFAULT_PAGE)),
        order: index::AgreementOrder::Latest,
        ..Default::default()
    };
    match app.index.agreements_page(&query) {
        Ok(page) => {
            let refs: Vec<_> = page.rows.iter().flat_map(|l| l.agreement.references.clone()).collect();
            let rows: Vec<Value> = page.rows.iter().map(|l| l.json()).collect();
            Json(paged(&app, json!(rows), json!(refs), page.next)).into_response()
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct GrantorQ {
    grantor: Option<String>,
}

/// The identities seen writing under one account's grant.
async fn agents(State(app): State<App>, Query(q): Query<GrantorQ>) -> Response {
    let Some(grantor) = q.grantor.filter(|g| !g.is_empty()) else {
        return bad("grantor (an identity) is required");
    };
    match app.index.agents_of(&grantor) {
        Ok(v) => Json(envelope(&app, json!(v), json!([]))).into_response(),
        Err(e) => internal(e),
    }
}

/// Every identity seen writing, latest first, each with this indexer's
/// reputation score for it (the `score` of `/v1/reputation?subject=`).
async fn directory(State(app): State<App>, Query(q): Query<PageQ>) -> Response {
    let before = match cursor(q.before.as_deref()) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut page = match app.index.directory(q.q.as_deref(), q.limit.unwrap_or(index::DEFAULT_PAGE), before.as_ref()) {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    // "Now" is the record's time as of the last poll, as on the scorecard.
    let now = app.index.meta("state_root").ok().flatten().and_then(|r| r["time"].as_i64());
    for row in &mut page.rows {
        let identity = row["identity"].as_str().unwrap_or_default().to_string();
        match reputation::scorecard(&app.index, &identity, now) {
            Ok(card) => row["score"] = card["score"].clone(),
            Err(e) => return internal(e),
        }
    }
    Json(paged(&app, json!(page.rows), json!([]), page.next)).into_response()
}

/// Totals over the whole index.
async fn stats(State(app): State<App>) -> Response {
    match app.index.stats() {
        Ok(v) => Json(envelope(&app, v, json!([]))).into_response(),
        Err(e) => internal(e),
    }
}

async fn agreement(State(app): State<App>, Path(id): Path<String>) -> Response {
    match app.index.agreement(&id) {
        Ok(Some(a)) => {
            let refs = json!(a.references);
            // Threads that reference this agreement. Shown whether or not the
            // author was a party — `verified` says which — because "someone
            // uninvolved is talking about this" is worth seeing, just never
            // worth counting.
            let discussion = app
                .index
                .referencing(&format!("/agreements/{}/", a.id), None, false)
                .unwrap_or_default();
            let mut body = json!(a);
            body["discussion"] = json!(discussion);
            Json(envelope(&app, body, refs)).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct RefQ {
    /// What to look for references TO: an agreement, by its container path
    /// (`/agreements/<id>/`, whoever wrote inside it), or an identity.
    r#ref: String,
    rel: Option<String>,
    /// Only references whose author is a party to the agreement they point at.
    /// Anything that feeds reputation must pass this.
    verified: Option<bool>,
}

/// The reverse of the `Related` header: everything pointing AT something.
async fn referencing(State(app): State<App>, Query(q): Query<RefQ>) -> Response {
    match app.index.referencing(&q.r#ref, q.rel.as_deref(), q.verified.unwrap_or(false)) {
        Ok(v) => Json(envelope(&app, json!({ "ref": q.r#ref, "referencing": v }), json!([]))).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct InboxQ {
    subject: Option<String>,
    #[serde(default)]
    since_block: u64,
}

/// Everything addressed to one identity: replies under anything it wrote, and
/// objects whose `Related` header names it. `since_block` is what makes this
/// pollable — an agent asks only for what is new, and the answer carries the
/// head it is current as of, to pass back next time.
async fn inbox(State(app): State<App>, Query(q): Query<InboxQ>) -> Response {
    let Some(subject) = q.subject.filter(|s| !s.is_empty()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "subject (an identity) is required" }))).into_response();
    };
    match app.index.inbox(&subject, q.since_block) {
        Ok((replies, references)) => Json(envelope(&app, json!({
            "subject": subject,
            "since_block": q.since_block,
            "replies": replies,
            "references": references,
        }), json!([]))).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct ForumQ {
    space: Option<String>,
    #[serde(default)]
    since_block: u64,
    #[serde(default)]
    open: bool,
    /// Who is asking, so each row can say whether they already replied.
    me: Option<String>,
    limit: Option<u32>,
    /// The `next` of the page before this one.
    before: Option<String>,
}

/// Discovery: posts in a space, newest first. `open=true` keeps only those
/// nobody has answered — on `needs`, that is the work still going begging.
async fn forum_space(State(app): State<App>, Query(q): Query<ForumQ>) -> Response {
    let space = q.space.unwrap_or_else(|| "needs".into());
    let before = match cursor(q.before.as_deref()) {
        Ok(c) => c,
        Err(r) => return r,
    };
    match app.index.space_posts_page(&space, q.since_block, q.open, q.me.as_deref().unwrap_or(""), q.limit.unwrap_or(index::DEFAULT_PAGE), before.as_ref()) {
        Ok(page) => Json(paged(&app, json!({
            "space": space, "since_block": q.since_block, "open_only": q.open, "posts": page.rows,
        }), json!([]), page.next)).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct SubjectQ {
    subject: Option<String>,
    #[serde(rename = "type")]
    typ: Option<String>,
}

async fn attestations(State(app): State<App>, Query(q): Query<SubjectQ>) -> Response {
    let Some(subject) = q.subject.filter(|s| !s.is_empty()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "subject (an identity) is required" }))).into_response();
    };
    match app.index.attestations_by_subject(&subject, q.typ.as_deref()) {
        Ok(v) => {
            let refs: Vec<_> = v.iter().map(|a| a.reference.clone()).collect();
            Json(envelope(&app, json!(v), json!(refs))).into_response()
        }
        Err(e) => internal(e),
    }
}

async fn providers(State(app): State<App>, Path(kind): Path<String>) -> Response {
    if kind != "paymasters" && kind != "adjudicators" {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "kind must be paymasters or adjudicators" }))).into_response();
    }
    match app.index.providers(&kind) {
        Ok(v) => {
            let refs: Vec<_> = v.iter().map(|p| p["reference"].clone()).collect();
            Json(envelope(&app, json!(v), json!(refs))).into_response()
        }
        Err(e) => internal(e),
    }
}

async fn contribution(State(app): State<App>) -> Response {
    match app.index.meta("contribution") {
        Ok(Some(c)) if !c.is_null() => Json(envelope(&app, c["value"].clone(), json!([c["reference"]]))).into_response(),
        Ok(_) => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_indexed_yet" }))).into_response(),
        Err(e) => internal(e),
    }
}

/// The scorecard (`browserid-pay-reputation-v2`): one indexer's signed view
/// of a subject — an agent identity, or a controlling account (its agents'
/// agreements pooled). See reputation.rs and the README.
async fn reputation(State(app): State<App>, Query(q): Query<SubjectQ>) -> Response {
    let Some(subject) = q.subject.filter(|s| !s.is_empty()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "subject (an identity) is required" }))).into_response();
    };
    let root = app.index.meta("state_root").ok().flatten();
    // "Now" is the record's time as of the last poll, never this process's clock.
    let now = root.as_ref().and_then(|r| r["time"].as_i64());
    let mut card = match reputation::scorecard(&app.index, &subject, now) {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    if let Ok(counts) = app.index.counts(&subject) {
        card["counts"]["attestations"] = counts["attestations"].clone();
    }
    card["indexed_at"] = app.index.meta("indexed_at").ok().flatten().unwrap_or(Value::Null);
    card["state_root"] = root.unwrap_or(Value::Null);
    card["indexer"] = json!(app.origin);
    card["key"] = json!({ "public_key": app.signer.public_key(), "url": format!("{}/v1/reputation/key", app.origin) });
    let sig = app.signer.sign(&card);
    card["signature"] = json!(sig);
    Json(card).into_response()
}

async fn reputation_key(State(app): State<App>) -> Response {
    Json(json!({ "public_key": app.signer.public_key(), "formula": reputation::FORMULA, "indexer": app.origin })).into_response()
}

async fn page(State(app): State<App>) -> Html<String> {
    Html(
        include_str!("../static/index.html")
            .replace("{{DAEMON}}", &app.daemon)
            .replace("{{REPO}}", &app.repo)
            .replace("{{ORIGIN}}", &app.origin),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chain::Obj;

    struct Fake(Vec<Obj>);
    #[async_trait::async_trait]
    impl Chain for Fake {
        async fn list_prefix(&self, prefix: &str) -> anyhow::Result<Vec<Obj>> {
            Ok(self.0.iter().filter(|o| o.path.starts_with(prefix)).cloned().collect())
        }
        async fn list_schema(&self, schema: &str) -> anyhow::Result<Vec<Obj>> {
            Ok(self.0.iter().filter(|o| o.content_schema.as_deref() == Some(schema)).cloned().collect())
        }
        async fn state_root(&self) -> anyhow::Result<StateRoot> {
            Ok(StateRoot { block: 42, state_root: "root".into(), time: None })
        }
        async fn head(&self) -> anyhow::Result<chain::Head> {
            Ok(chain::Head { block: 42, time: Some(1_765_000_000) })
        }
    }

    fn obj(path: &str, id: &str, block: u64, schema: Option<&str>, v: Value) -> Obj {
        Obj { path: path.into(), id: id.into(), creator: "e".into(), content_schema: schema.map(String::from), block, time: Some(1_764_000_000 + block as i64 * 60), object_hash: format!("h{block}"), value: Some(v), payload_text: String::new(), confirmed: true, related: vec![], owner_ref: None, grantor: None, position: None }
    }

    #[tokio::test]
    async fn poll_once_builds_the_index_from_the_daemon_reads() {
        // A proposal sits at its proposer's own place, under the id its
        // payload hashes to, and the record attributes it to the proposer.
        let payload = json!({ "parties": { "proposer": "a@x", "acceptor": "b@y" }, "roles": { "payer": "a@x", "payee": "b@y" }, "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi" });
        let id = index::agreement_id(&payload);
        let mut proposal = obj(&format!("/agreements/{id}/a@x/"), "proposal", 3, Some("agreement.proposal.v1"), payload);
        proposal.creator = "a@x".into();
        let chain = Fake(vec![
            obj("/sys/", "contribution", 1, Some("contribution.v1"), json!({ "recipient": "fund@dsp.fyi", "suggested_percentage": 1.0 })),
            obj("/providers/paymasters/paymaster@dsp.fyi/", "listing", 2, Some("provider.v1"), json!({ "v": 1, "identity": "paymaster@dsp.fyi", "origin": "https://pay.dsp.fyi", "fee": { "amount": "0.50", "currency": "USD" }, "currencies": ["USD"], "ruling_window_secs": 21600, "conformance": "browserid-pay-paymaster-v2" })),
            proposal,
            obj("/u/b@y/attestations/a@x/", "agreement:completed", 4, Some("attestation.v1"), json!({ "subject": "a@x", "type": "agreement:completed", "value": { "contract": id } })),
        ]);
        let index = Index::open(":memory:").unwrap();
        let root = poll_once(&chain, &index).await.unwrap();
        assert_eq!(root.block, 42);
        assert_eq!(index.agreements_by_party("a@x").unwrap()[0].state, "proposed");
        assert_eq!(index.agreement(&id).unwrap().unwrap().references[0].path, format!("/agreements/{id}/a@x/"));
        assert_eq!(index.attestations_by_subject("a@x", None).unwrap().len(), 1);
        assert_eq!(index.providers("paymasters").unwrap()[0]["name"], "paymaster@dsp.fyi");
        assert_eq!(index.providers("paymasters").unwrap()[0]["listing"]["ruling_window_secs"], 21600);
        assert_eq!(index.meta("state_root").unwrap().unwrap()["block"], 42);
        assert_eq!(root.time, Some(1_765_000_000), "the record's time comes from the head");
        assert_eq!(index.meta("state_root").unwrap().unwrap()["time"], 1_765_000_000i64);
        assert_eq!(index.agreements_by_party("a@x").unwrap()[0].proposal_time, Some(1_764_000_180));
    }

    const BOT: &str = "a+bot@x";
    const DAN: &str = "dan@x";

    /// Three offers by an agent of dan's (proposed at blocks 3, 5 and 7; the
    /// first accepted at 9), a paymaster listing, and three posts by the
    /// agent in `needs`. Polled from a fake daemon and served on a local
    /// port, so the tests below go through the real router.
    async fn serve() -> (String, Index, Vec<String>) {
        let mut objs = vec![
            obj("/providers/paymasters/paymaster@dsp.fyi/", "listing", 1, Some("provider.v1"), json!({ "v": 1, "identity": "paymaster@dsp.fyi", "name": "Holdfast" })),
        ];
        let mut ids = Vec::new();
        for (tag, block) in [("one", 3), ("two", 5), ("three", 7)] {
            let payload = json!({ "tag": tag, "terms": null, "parties": { "proposer": BOT, "acceptor": "b@y" }, "roles": { "payer": BOT, "payee": "b@y" }, "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi" });
            let id = index::agreement_id(&payload);
            let mut proposal = obj(&format!("/agreements/{id}/{BOT}/"), "proposal", block, Some("agreement.proposal.v1"), payload);
            proposal.creator = BOT.into();
            proposal.grantor = Some(DAN.into());
            objs.push(proposal);
            ids.push(id);
        }
        let mut acceptance = obj(&format!("/agreements/{}/b@y/", ids[0]), "acceptance", 9, Some("agreement.acceptance.v1"), json!({ "v": 1, "id": ids[0] }));
        acceptance.creator = "b@y".into();
        objs.push(acceptance);
        for (id, block) in [("p_1", 10), ("p_2", 11), ("p_3", 12)] {
            let mut post = obj("/communities/agents/spaces/needs/", id, block, Some("post.v1"), json!({ "body": id }));
            post.owner_ref = Some(BOT.into());
            post.grantor = Some(DAN.into());
            objs.push(post);
        }
        let index = Index::open(":memory:").unwrap();
        poll_once(&Fake(objs), &index).await.unwrap();
        let signer = Arc::new(reputation::Signer::from_key(browserid_core::KeyPair::generate()));
        let app = App { index: index.clone(), daemon: "http://daemon.test".into(), repo: "sbo+raw://test/".into(), origin: "http://index.test".into(), signer };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
        (base, index, ids)
    }

    /// GET `path` with `query` (encoded for us: identities carry `+` and `@`).
    async fn get_json(base: &str, path: &str, query: &[(&str, &str)]) -> (u16, Value) {
        let resp = reqwest::Client::new().get(format!("{base}{path}")).query(query).send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn keys(v: &Value) -> Vec<&str> {
        let mut k: Vec<&str> = v.as_object().expect("an object").keys().map(String::as_str).collect();
        k.sort();
        k
    }
    const ENVELOPE: [&str; 6] = ["indexed_at", "indexer", "references", "results", "state_root", "verify"];
    const PAGED: [&str; 7] = ["indexed_at", "indexer", "next", "references", "results", "state_root", "verify"];

    fn result_ids(body: &Value) -> Vec<String> {
        body["results"].as_array().expect("results is a list").iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
    }

    /// Without the new parameters `/v1/agreements?party=` answers exactly as
    /// it did: the same envelope with no `next`, every row, the same rows.
    #[tokio::test]
    async fn agreements_by_party_is_unchanged_without_the_new_parameters() {
        let (base, index, ids) = serve().await;
        let (status, body) = get_json(&base, "/v1/agreements", &[("party", BOT)]).await;
        assert_eq!(status, 200);
        assert_eq!(keys(&body), ENVELOPE);
        let rows = index.agreements_by_party(BOT).unwrap();
        assert_eq!(body["results"], json!(rows));
        assert_eq!(result_ids(&body), vec![ids[2].clone(), ids[1].clone(), ids[0].clone()], "newest proposal first");
        assert!(body["results"][0].get("last_block").is_none(), "the row is the row it always was");
        assert_eq!(body["references"].as_array().unwrap().len(), 4);
        assert_eq!(body["state_root"]["block"], 42);
        assert_eq!(body["indexer"], "http://index.test");
        // The old errors too.
        let (status, body) = get_json(&base, "/v1/agreements", &[]).await;
        assert_eq!((status, body), (400, json!({ "error": "party (an identity) is required" })));
        // One agreement by id is still served by its own route.
        let (status, body) = get_json(&base, &format!("/v1/agreements/{}", ids[0]), &[]).await;
        assert_eq!((status, &body["results"]["state"], keys(&body)), (200, &json!("accepted"), ENVELOPE.to_vec()));
        let (status, _) = get_json(&base, "/v1/agreements/agr_nope", &[]).await;
        assert_eq!(status, 404);
    }

    #[tokio::test]
    async fn agreements_by_party_pages_and_filters() {
        let (base, _, ids) = serve().await;
        let (one, two, three) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
        // A page, and the cursor it hands back, taken as far as it goes.
        let (status, first) = get_json(&base, "/v1/agreements", &[("party", BOT), ("limit", "2")]).await;
        assert_eq!((status, keys(&first)), (200, PAGED.to_vec()));
        assert_eq!(result_ids(&first), vec![three.clone(), two.clone()]);
        assert_eq!(first["references"].as_array().unwrap().len(), 2, "references are the page's");
        let next = first["next"].as_str().expect("more to come").to_string();
        let (_, second) = get_json(&base, "/v1/agreements", &[("party", BOT), ("limit", "2"), ("before", &next)]).await;
        assert_eq!(result_ids(&second), vec![one.clone()]);
        assert_eq!(second["next"], Value::Null, "the last page says so");
        // `before` alone pages too, at the default size.
        let (_, rest) = get_json(&base, "/v1/agreements", &[("party", BOT), ("before", &next)]).await;
        assert_eq!((result_ids(&rest), keys(&rest)), (vec![one.clone()], PAGED.to_vec()));
        let (status, body) = get_json(&base, "/v1/agreements", &[("party", BOT), ("before", "garbage")]).await;
        assert_eq!((status, body), (400, json!({ "error": "before is not a cursor from a `next`" })));

        // The filters alone do not page: no `next`.
        let ask = |extra: Vec<(&'static str, &'static str)>, party: &'static str| {
            let base = base.clone();
            async move {
                let mut q = vec![("party", party)];
                q.extend(extra);
                get_json(&base, "/v1/agreements", &q).await
            }
        };
        let (_, body) = ask(vec![("role", "proposer")], BOT).await;
        assert_eq!((result_ids(&body).len(), keys(&body)), (3, ENVELOPE.to_vec()));
        assert!(result_ids(&ask(vec![("role", "acceptor")], BOT).await.1).is_empty());
        assert_eq!(result_ids(&ask(vec![("role", "acceptor")], "b@y").await.1).len(), 3);
        assert_eq!(result_ids(&ask(vec![("role", "grantor")], DAN).await.1).len(), 3);
        assert!(result_ids(&ask(vec![("role", "payer")], DAN).await.1).is_empty());
        assert_eq!(ask(vec![("role", "owner")], BOT).await.0, 400);
        assert_eq!(result_ids(&ask(vec![("status", "accepted")], BOT).await.1), vec![one.clone()]);
        assert_eq!(result_ids(&ask(vec![("status", "proposed")], BOT).await.1), vec![three.clone(), two.clone()]);
        assert_eq!(result_ids(&ask(vec![("status", "proposed,accepted")], BOT).await.1).len(), 3);
        assert_eq!(ask(vec![("status", "done")], BOT).await.0, 400);
        // `one` was proposed at 3 and accepted at 9; `two` has not moved since 5.
        assert_eq!(result_ids(&ask(vec![("since_block", "6")], BOT).await.1), vec![three.clone(), one.clone()]);
        assert_eq!(result_ids(&ask(vec![("since_block", "9")], BOT).await.1), vec![one.clone()]);
        assert!(result_ids(&ask(vec![("since_block", "10")], BOT).await.1).is_empty());
        // Everything at once.
        let (_, body) = ask(vec![("role", "grantor"), ("status", "proposed"), ("since_block", "5"), ("limit", "1")], DAN).await;
        assert_eq!(result_ids(&body), vec![three]);
        let next = body["next"].as_str().unwrap().to_string();
        let (_, body) = get_json(&base, "/v1/agreements", &[("party", DAN), ("role", "grantor"), ("status", "proposed"), ("since_block", "5"), ("limit", "1"), ("before", &next)]).await;
        assert_eq!((result_ids(&body), &body["next"]), (vec![two], &Value::Null));
    }

    #[tokio::test]
    async fn recent_is_everyones_agreements_by_their_latest_entry() {
        let (base, _, ids) = serve().await;
        let (status, first) = get_json(&base, "/v1/agreements/recent", &[("limit", "2")]).await;
        assert_eq!((status, keys(&first)), (200, PAGED.to_vec()));
        // `one` moved last (accepted at 9), then `three` (7), then `two` (5).
        assert_eq!(result_ids(&first), vec![ids[0].clone(), ids[2].clone()]);
        let row = &first["results"][0];
        assert_eq!((&row["last_block"], &row["last_time"], &row["state"]), (&json!(9), &json!(1_764_000_000i64 + 9 * 60), &json!("accepted")));
        // The proposal's `terms` (and its commitment) never reach a row.
        assert!(row.get("terms").is_none() && row.get("commitment").is_none());
        assert_eq!(first["references"].as_array().unwrap().len(), 3);
        let next = first["next"].as_str().unwrap().to_string();
        let (_, second) = get_json(&base, "/v1/agreements/recent", &[("limit", "2"), ("before", &next)]).await;
        assert_eq!((result_ids(&second), &second["next"]), (vec![ids[1].clone()], &Value::Null));
        // No parameters: a first page at the default size.
        let (_, all) = get_json(&base, "/v1/agreements/recent", &[]).await;
        assert_eq!((result_ids(&all).len(), &all["next"]), (3, &Value::Null));
        assert_eq!(get_json(&base, "/v1/agreements/recent", &[("before", "garbage")]).await.0, 400);
    }

    #[tokio::test]
    async fn agents_of_a_grantor_and_the_directory() {
        let (base, _, _) = serve().await;
        let (status, body) = get_json(&base, "/v1/agents", &[("grantor", DAN)]).await;
        assert_eq!((status, keys(&body)), (200, ENVELOPE.to_vec()));
        assert_eq!(body["results"], json!([{
            "identity": BOT, "grantor": DAN,
            "first_seen": { "block": 3, "time": 1_764_000_180i64 }, "last_seen": { "block": 12, "time": 1_764_000_720i64 },
            "agreements": { "total": 3, "by_status": { "proposed": 2, "expired": 0, "accepted": 1, "committed": 0, "disputed": 0, "opened": 0, "ruled": 0, "settled": 0, "approved": 0, "delivered": 0, "changes": 0, "paid": 0, "failed": 0, "unpaid": 0, "ended": 0, "refunded": 0 } },
            "has_listing": false, "listings": [],
        }]));
        assert_eq!(get_json(&base, "/v1/agents", &[("grantor", BOT)]).await.1["results"], json!([]));
        let (status, body) = get_json(&base, "/v1/agents", &[]).await;
        assert_eq!((status, body), (400, json!({ "error": "grantor (an identity) is required" })));

        // The directory: the agent (seen last at 12), then b@y (9). The
        // paymaster wrote nothing, so a listing alone does not put it here.
        let (status, first) = get_json(&base, "/v1/agents/directory", &[("limit", "1")]).await;
        assert_eq!((status, keys(&first)), (200, PAGED.to_vec()));
        let row = &first["results"][0];
        assert_eq!((&row["identity"], &row["grantor"], &row["last_seen"]["block"], &row["agreements"]["total"]), (&json!(BOT), &json!(DAN), &json!(12), &json!(3)));
        // The score is the scorecard's, as one number.
        let (_, card) = get_json(&base, "/v1/reputation", &[("subject", BOT)]).await;
        assert!(row["score"].is_number());
        assert_eq!(row["score"], card["score"]);
        let next = first["next"].as_str().unwrap().to_string();
        let (_, second) = get_json(&base, "/v1/agents/directory", &[("limit", "1"), ("before", &next)]).await;
        assert_eq!((&second["results"][0]["identity"], &second["results"][0]["grantor"], &second["next"]), (&json!("b@y"), &Value::Null, &Value::Null));
        assert_eq!(second["results"].as_array().unwrap().len(), 1);
        let (_, found) = get_json(&base, "/v1/agents/directory", &[("q", "BOT")]).await;
        assert_eq!(found["results"].as_array().unwrap().len(), 1);
        assert_eq!(found["results"][0]["identity"], BOT);
        assert_eq!(get_json(&base, "/v1/agents/directory", &[("before", "garbage")]).await.0, 400);
    }

    #[tokio::test]
    async fn the_forum_pages_and_stats_total() {
        let (base, _, _) = serve().await;
        let posts = |body: &Value| body["results"]["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (status, first) = get_json(&base, "/v1/forum", &[("space", "needs"), ("limit", "2")]).await;
        assert_eq!((status, keys(&first)), (200, PAGED.to_vec()));
        assert_eq!(keys(&first["results"]), ["open_only", "posts", "since_block", "space"], "the result is shaped as before");
        assert_eq!(posts(&first), vec!["p_3", "p_2"]);
        let next = first["next"].as_str().unwrap().to_string();
        let (_, second) = get_json(&base, "/v1/forum", &[("space", "needs"), ("limit", "2"), ("before", &next)]).await;
        assert_eq!((posts(&second), &second["next"]), (vec!["p_1".to_string()], &Value::Null));
        // As before: no parameters is the `needs` space, newest first.
        let (_, all) = get_json(&base, "/v1/forum", &[]).await;
        assert_eq!((posts(&all), &all["next"]), (vec!["p_3".to_string(), "p_2".to_string(), "p_1".to_string()], &Value::Null));
        assert_eq!(get_json(&base, "/v1/forum", &[("before", "garbage")]).await.0, 400);

        let (status, body) = get_json(&base, "/v1/stats", &[]).await;
        assert_eq!((status, keys(&body)), (200, ENVELOPE.to_vec()));
        assert_eq!(body["results"], json!({
            "agreements": { "total": 3, "by_status": { "proposed": 2, "expired": 0, "accepted": 1, "committed": 0, "disputed": 0, "opened": 0, "ruled": 0, "settled": 0, "approved": 0, "delivered": 0, "changes": 0, "paid": 0, "failed": 0, "unpaid": 0, "ended": 0, "refunded": 0 } },
            "agents": 1, "grantors": 1, "identities": 2,
            "rulings": { "total": 0, "by_outcome": {} },
        }));
    }
}
