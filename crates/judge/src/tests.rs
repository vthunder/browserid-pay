//! The adjudicator against a fake record: what it keeps, when it opens,
//! when it rules, and what it does after.

use super::*;
use axum::extract::{Path, Query};
use std::collections::HashMap;

const ORIGIN: &str = "https://judge.test";
const JUDGE: &str = "judge@dsp.fyi";
const PAYMASTER: &str = "paymaster@dsp.test";
const A: &str = "a@x.test";
const B: &str = "b@y.test";
/// Where a fresh fake record's clock starts.
const T0: i64 = 1_800_000_000;
const WINDOW: i64 = 3600;

/// The one place a test builds an `ObjectView`.
fn view(path: &str, id: &str, creator: &str, value: Value, landed: Option<(u64, i64)>) -> ObjectView {
    ObjectView {
        path: path.into(),
        id: id.into(),
        creator: creator.into(),
        grantor: None,
        value,
        confirmed: landed.is_some(),
        block: landed.map(|l| l.0),
        time: landed.map(|l| l.1),
    }
}

struct FakeChain {
    objects: Mutex<HashMap<(String, String), ObjectView>>,
    /// The record's current time.
    time: Mutex<i64>,
}

impl FakeChain {
    /// A record that already holds the paymaster's listing with its sealing
    /// key (and no origin: nobody is called unless a test lists one).
    fn new() -> Arc<Self> {
        let path = chain::listing_path("paymasters", PAYMASTER);
        let listing = view(&path, "listing", PAYMASTER, paymaster_listing(""), Some((1, T0)));
        Arc::new(Self { objects: Mutex::new(HashMap::from([((path, "listing".to_string()), listing)])), time: Mutex::new(T0) })
    }
    fn now(&self) -> i64 {
        *self.time.lock().unwrap()
    }
    fn set_time(&self, t: i64) {
        *self.time.lock().unwrap() = t;
    }
    /// A landed entry. Each one lands in a later block than the one before
    /// it and 20 seconds later on the record's clock, so tests exercise the
    /// record's order rather than HashMap iteration order.
    fn put(&self, path: &str, id: &str, creator: &str, value: Value) {
        let time = self.now() + 20;
        self.set_time(time);
        let mut objs = self.objects.lock().unwrap();
        let block = objs.values().filter_map(|o| o.block).max().unwrap_or(99) + 1;
        objs.insert((path.into(), id.into()), view(path, id, creator, value, Some((block, time))));
    }
    /// An entry that was submitted and has not landed.
    fn put_pending(&self, path: &str, id: &str, creator: &str, value: Value) {
        self.objects.lock().unwrap().insert((path.into(), id.into()), view(path, id, creator, value, None));
    }
    fn get(&self, path: &str, id: &str) -> Option<ObjectView> {
        self.objects.lock().unwrap().get(&(path.to_string(), id.to_string())).cloned()
    }
    fn count(&self) -> usize {
        self.objects.lock().unwrap().len()
    }

    /// The proposal and its acceptance, each under its writer's own name.
    fn put_agreement(&self, d: &Deal) {
        self.put(&chain::agreement::writer_path(&d.id, A), "proposal", A, d.proposal.clone());
        self.put(&chain::agreement::writer_path(&d.id, B), "acceptance", B, json!({ "v": 1, "id": d.id }));
    }
    fn put_committed(&self, d: &Deal) {
        self.put(&chain::agreement::writer_path(&d.id, PAYMASTER), "committed", PAYMASTER, json!({ "v": 1, "id": d.id }));
    }
    /// One piece of evidence under its writer's own name, naming the
    /// agreement and its writer as every entry must.
    fn put_evidence(&self, d: &Deal, eid: &str, who: &str, kind: &str, more: Value) {
        self.put(&chain::agreement::evidence_path(&d.id, who), eid, who, ev(d, who, kind, more));
    }
    fn judges(&self, d: &Deal, entry: &str) -> Option<ObjectView> {
        self.get(&chain::agreement::writer_path(&d.id, JUDGE), entry)
    }
    fn attestation(&self, party: &str) -> Value {
        self.get(&format!("/u/{JUDGE}/attestations/{party}/"), "agreement:ruled").expect("attestation").value["value"].clone()
    }
}

fn ev(d: &Deal, who: &str, kind: &str, more: Value) -> Value {
    let mut v = json!({ "v": 1, "id": d.id, "kind": kind, "by": who });
    for (k, x) in more.as_object().cloned().unwrap_or_default() {
        v[k] = x;
    }
    v
}

#[async_trait]
impl ChainReader for FakeChain {
    async fn get_object(&self, path: &str, id: &str) -> anyhow::Result<Option<ObjectView>> {
        Ok(self.get(path, id))
    }
    async fn list_prefix(&self, prefix: &str) -> anyhow::Result<Vec<ObjectView>> {
        Ok(self.objects.lock().unwrap().values().filter(|o| o.path.starts_with(prefix)).cloned().collect())
    }
    async fn now(&self) -> anyhow::Result<i64> {
        Ok(FakeChain::now(self))
    }
}
#[async_trait]
impl ChainWriter for FakeChain {
    async fn submit(&self, _wire: Vec<u8>) -> anyhow::Result<String> {
        anyhow::bail!("tests post through the test actor")
    }
}

/// Stands in for the provisioned identity: what it posts lands on the fake
/// record at once, attributed to the judge.
struct TestActor(Arc<FakeChain>);
#[async_trait]
impl Actor for TestActor {
    async fn me(&self) -> Option<String> {
        Some(JUDGE.into())
    }
    async fn post(&self, spec: WriteSpec) -> anyhow::Result<String> {
        self.0.put(&spec.path, &spec.id, JUDGE, serde_json::from_slice(&spec.payload)?);
        Ok("fake".into())
    }
    async fn sign_in(&self, origin: &str) -> anyhow::Result<String> {
        Ok(format!("{JUDGE} for {origin}"))
    }
}

/// Answers with a canned ruling and keeps what the model would have been given.
struct FakeRuler {
    ruling: Value,
    seen: Mutex<Vec<Value>>,
    /// The system prompt each case would have been given.
    prompts: Mutex<Vec<String>>,
}
#[async_trait]
impl Ruler for FakeRuler {
    async fn rule(&self, case: &CaseFile) -> anyhow::Result<Value> {
        self.seen.lock().unwrap().push(case.for_model());
        self.prompts.lock().unwrap().push(case.instructions());
        Ok(self.ruling.clone())
    }
}
impl FakeRuler {
    fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

fn payer_wins() -> Value {
    json!({ "outcome": "payer", "fee": "escrow", "reasoning": "nothing shown delivered" })
}

fn app_with(chain: Arc<FakeChain>, ruling: Value, paymasters: Vec<String>) -> (App, Arc<FakeRuler>) {
    // Never created: a test app persists nothing (cases in memory, seal from
    // a fixed secret, no stored identity).
    let dir = std::env::temp_dir().join(format!("judge-test-unused-{}", rand::random::<u64>()));
    let cfg = Config {
        port: 0, origin: ORIGIN.into(), data_dir: dir.to_string_lossy().into(), broker: "https://idp.test".into(),
        handle: "judge".into(), chain_audience: chain::DEFAULT_REPO.into(), daemon: "http://x".into(),
        paymasters, price_amount: "5.00".into(), price_currency: "USD".into(), anthropic_api_key: String::new(),
        anthropic_model: "m".into(), dev: true, response_window_secs: WINDOW,
    };
    let ruler = Arc::new(FakeRuler { ruling, seen: Mutex::new(vec![]), prompts: Mutex::new(vec![]) });
    let app = App {
        cfg: Arc::new(cfg), cases: Cases::open(":memory:").unwrap(), seal: Arc::new(seal::SealKey::from_secret([3u8; 64])),
        identity: Arc::new(Identity::new(dir.join("cred.json"))), reader: chain.clone(), writer: chain.clone(),
        actor: Arc::new(TestActor(chain)), ruler: ruler.clone(),
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        ruling_now: Default::default(), set_up_at: Default::default(),
    };
    (app, ruler)
}

fn app(chain: Arc<FakeChain>, ruling: Value) -> (App, Arc<FakeRuler>) {
    app_with(chain, ruling, vec![])
}

fn terms() -> Value {
    json!({ "v": 1, "salt": "s", "price": { "amount": "50.00", "currency": "USD" }, "obligations": [], "fees": { "paymaster": "0.50", "adjudicator": "5.00" } })
}

/// A test agreement: its proposal and the id that is the proposal's hash.
struct Deal {
    proposal: Value,
    id: String,
}

/// A proposes to B, with this judge as adjudicator; `change` edits the
/// proposal before its id is taken.
fn deal_with(change: impl FnOnce(&mut Value)) -> Deal {
    let mut proposal = json!({ "v": 1, "mode": "commitment", "commitment": commitment(&terms()),
        "parties": { "proposer": A, "acceptor": B }, "roles": { "payer": A, "payee": B },
        "adjudicator": JUDGE, "paymaster": PAYMASTER,
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" }, "expires_at": 1_900_000_000 });
    change(&mut proposal);
    let id = chain::agreement::agreement_id(&proposal);
    Deal { proposal, id }
}

fn deal() -> Deal {
    deal_with(|_| {})
}

async fn answer(r: Response) -> (StatusCode, Value) {
    let status = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Seal `plain` to the judge and send it as material for `id`.
async fn send(app: &App, id: &str, plain: Value) -> (StatusCode, Value) {
    let sealed = seal::seal_to(&app.seal.public_b64(), &serde_json::to_vec(&plain).unwrap()).unwrap();
    answer(api_material(State(app.clone()), Json(MaterialBody { agreement: id.into(), sealed })).await).await
}

async fn state(app: &App, id: &str) -> &'static str {
    look(app, id).await.unwrap().state
}

/// An open case: the agreement, the paymaster's `committed`, A's dispute,
/// and the terms sent in. The last thing on the record is the judge's
/// `opened`, so the record's time is that entry's time.
async fn open_case(ruling: Value) -> (Arc<FakeChain>, App, Arc<FakeRuler>, Deal) {
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    chain.put_committed(&d);
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({ "note": "half" }));
    let (app, ruler) = app(chain.clone(), ruling);
    let (status, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v["state"].as_str()), (StatusCode::OK, Some("open")), "{v}");
    assert_eq!(chain.judges(&d, "opened").unwrap().time, Some(chain.now()));
    (chain, app, ruler, d)
}

#[test]
fn roles_from_a_proposal() {
    let p = json!({ "roles": { "payer": "a@x", "payee": "b@y" } });
    assert_eq!(party_role(&p, "a@x"), "payer");
    assert_eq!(party_role(&p, "b@y"), "payee");
    assert_eq!(party_role(&p, "c@z"), "party");
}

#[test]
fn commitment_is_key_order_independent() {
    let a = json!({ "b": 1, "a": [1, { "y": 2, "x": 1 }] });
    let b = json!({ "a": [1, { "x": 1, "y": 2 }], "b": 1 });
    assert_eq!(commitment(&a), commitment(&b));
    assert!(commitment(&a).starts_with("sha256:"));
}

/// Material proves itself by its hash or it is not kept: nobody is asked
/// who they are, so nothing else could vouch for it.
#[tokio::test]
async fn material_that_matches_nothing_is_refused() {
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    let content = json!({ "summaries": ["one", "two"] });
    chain.put_evidence(&d, "ev_1", B, "delivery", json!({ "commitment": content_commitment(&content) }));
    let (app, _) = app(chain.clone(), payer_wins());

    // Terms other than the ones the proposal committed to.
    let (status, v) = send(&app, &d.id, json!({ "terms": { "price": { "amount": "1.00", "currency": "USD" } } })).await;
    assert_eq!((status, v), (StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": "no_match" })));
    // A content whose hash is on no delivery or handoff.
    let (status, v) = send(&app, &d.id, json!({ "content": "something else" })).await;
    assert_eq!((status, v), (StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": "no_match" })));
    // A hash that is on the record only in a stranger's entry, in an entry
    // that has not landed, or in an entry of another kind, matches nothing.
    let other = json!("the other file");
    let c = json!({ "commitment": content_commitment(&other) });
    chain.put(&chain::agreement::evidence_path(&d.id, "z@z.test"), "ev_z", "z@z.test", ev(&d, "z@z.test", "delivery", c.clone()));
    chain.put_pending(&chain::agreement::evidence_path(&d.id, B), "ev_p", B, ev(&d, B, "delivery", c.clone()));
    chain.put_evidence(&d, "ev_ack", A, "acknowledgement", c);
    let (status, _) = send(&app, &d.id, json!({ "content": other })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(app.cases.get(&d.id).unwrap().is_none(), "nothing was kept");
    assert!(app.cases.material(&d.id).unwrap().is_empty());

    // Not material at all.
    let (status, v) = answer(api_material(State(app.clone()), Json(MaterialBody { agreement: d.id.clone(), sealed: "bm90IHNlYWxlZA".into() })).await).await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")));
    let (status, _) = send(&app, &d.id, json!({ "terms": terms(), "content": "both" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, &d.id, json!({ "note": "neither" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // An agreement the record does not have.
    let unknown = deal_with(|p| p["expires_at"] = json!(1));
    let (status, v) = send(&app, &unknown.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::NOT_FOUND, Some("no_agreement")));

    // What does match is kept, with the entries it matched. A string is
    // hashed as it is, JSON in its canonical form.
    let (status, v) = send(&app, &d.id, json!({ "content": content })).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "matched": ["ev_1"], "state": "none" })));
    chain.put_evidence(&d, "ev_2", A, "handoff", json!({ "commitment": content_commitment(&json!("the inputs")) }));
    chain.put_evidence(&d, "ev_3", B, "delivery", json!({ "commitment": content_commitment(&json!("the inputs")) }));
    let (status, v) = send(&app, &d.id, json!({ "content": "the inputs" })).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "matched": ["ev_2", "ev_3"], "state": "none" })));
    let kept = app.cases.material(&d.id).unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!((kept[0].content.clone(), kept[0].evidence_ids.clone()), (content.clone(), vec!["ev_1".to_string()]));
    assert_eq!(kept[0].hash, content_commitment(&content));
}

/// The terms may arrive before the dispute has landed: they are kept, the
/// case waits, and it opens the next time the adjudicator is told to look.
#[tokio::test]
async fn terms_before_the_dispute_wait_then_open_on_look() {
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    chain.put_committed(&d);
    let (app, _) = app(chain.clone(), payer_wins());
    assert_eq!(state(&app, &d.id).await, "none");

    // The dispute has been submitted and has not landed.
    chain.put_pending(&chain::agreement::evidence_path(&d.id, A), "ev_dispute", A, ev(&d, A, "dispute", json!({ "note": "late" })));
    let (status, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "matched": ["terms"], "state": "waiting" })));
    assert_eq!(state(&app, &d.id).await, "waiting");
    assert!(chain.judges(&d, "opened").is_none());
    // The timer rechecks open cases only: a waiting one is not its business.
    assert!(app.cases.open_ids().unwrap().is_empty());

    // A stranger's dispute opens nothing, nor one that names another writer.
    chain.put(&chain::agreement::evidence_path(&d.id, "z@z.test"), "ev_z", "z@z.test", ev(&d, "z@z.test", "dispute", json!({})));
    chain.put(&chain::agreement::evidence_path(&d.id, B), "ev_as_a", B, ev(&d, A, "dispute", json!({})));
    assert_eq!(state(&app, &d.id).await, "waiting");

    // It lands; told to look, the adjudicator opens the case.
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({ "note": "late" }));
    assert_eq!(state(&app, &d.id).await, "open");
    let opened = chain.judges(&d, "opened").expect("opened is on the record");
    assert_eq!(opened.value, json!({ "v": 1, "id": d.id, "window_secs": WINDOW }));
    assert_eq!(app.cases.open_ids().unwrap(), vec![d.id.clone()]);

    // Looking again writes nothing: the window started once.
    let entries = chain.count();
    assert_eq!(state(&app, &d.id).await, "open");
    tick(&app).await;
    assert_eq!(chain.count(), entries);
    assert_eq!(chain.judges(&d, "opened").unwrap().time, opened.time);
}

/// No money, no case: only the named paymaster's own landed `committed`
/// counts.
#[tokio::test]
async fn no_opening_without_the_paymasters_committed() {
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({}));
    let (app, _) = app(chain.clone(), payer_wins());
    let (_, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!(v["state"], "waiting");

    // Somebody else's `committed`, under their own name.
    chain.put(&chain::agreement::writer_path(&d.id, "z@z.test"), "committed", "z@z.test", json!({ "v": 1, "id": d.id }));
    assert_eq!(state(&app, &d.id).await, "waiting");
    // The paymaster's, not landed yet.
    let path = chain::agreement::writer_path(&d.id, PAYMASTER);
    chain.put_pending(&path, "committed", PAYMASTER, json!({ "v": 1, "id": d.id }));
    assert_eq!(state(&app, &d.id).await, "waiting");
    // At the paymaster's path, attributed to another writer.
    chain.put(&path, "committed", "z@z.test", json!({ "v": 1, "id": d.id }));
    assert_eq!(state(&app, &d.id).await, "waiting");
    // The paymaster's, for another agreement.
    chain.put(&path, "committed", PAYMASTER, json!({ "v": 1, "id": "agr_other" }));
    assert_eq!(state(&app, &d.id).await, "waiting");
    assert!(chain.judges(&d, "opened").is_none());

    chain.put_committed(&d);
    assert_eq!(state(&app, &d.id).await, "open");
    assert!(chain.judges(&d, "opened").is_some());
}

/// A case needs both signatures on the record.
#[tokio::test]
async fn no_opening_without_the_acceptance() {
    let chain = FakeChain::new();
    let d = deal();
    chain.put(&chain::agreement::writer_path(&d.id, A), "proposal", A, d.proposal.clone());
    chain.put_committed(&d);
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({}));
    let (app, _) = app(chain.clone(), payer_wins());
    let (_, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!(v["state"], "waiting");
    chain.put(&chain::agreement::writer_path(&d.id, B), "acceptance", B, json!({ "v": 1, "id": d.id }));
    assert_eq!(state(&app, &d.id).await, "open");
}

/// A public proposal carries its terms: nobody has to send them.
#[tokio::test]
async fn a_public_proposal_opens_without_any_material() {
    let chain = FakeChain::new();
    let d = deal_with(|p| {
        p["mode"] = json!("public");
        p["terms"] = terms();
        p.as_object_mut().unwrap().remove("commitment");
    });
    chain.put_agreement(&d);
    chain.put_committed(&d);
    let (app, ruler) = app(chain.clone(), payer_wins());
    assert_eq!(state(&app, &d.id).await, "none");
    chain.put_evidence(&d, "ev_dispute", B, "dispute", json!({}));
    assert_eq!(state(&app, &d.id).await, "open");
    // There is no commitment for sent terms to match.
    let (status, _) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    // It is ruled on the proposal's own terms.
    chain.set_time(chain.judges(&d, "opened").unwrap().time.unwrap() + WINDOW + 1);
    tick(&app).await;
    assert_eq!(ruler.seen()[0]["terms"], terms());
    assert_eq!(ruler.seen()[0]["dispute"]["by"], B);
    assert_eq!(state(&app, &d.id).await, "ruled");
}

/// The other party answers on the record and opens its delivery; the
/// adjudicator rules as soon as that `response` has landed, without waiting
/// for the window.
#[tokio::test]
async fn it_rules_on_the_other_partys_confirmed_response() {
    let (chain, app, ruler, d) = open_case(json!({ "outcome": "payee", "fee": "escrow", "reasoning": "opened content matches the terms" })).await;
    let content = json!({ "summaries": ["one", "two"] });
    let hash = content_commitment(&content);
    chain.put_evidence(&d, "ev_1", B, "delivery", json!({ "commitment": hash }));
    let (status, v) = send(&app, &d.id, json!({ "content": content })).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "matched": ["ev_1"], "state": "open" })));

    // Nothing is due: no response, and the window is still running.
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    // A response that has not landed is not a response yet.
    chain.put_pending(&chain::agreement::evidence_path(&d.id, B), "ev_r", B, ev(&d, B, "response", json!({ "note": "all ten" })));
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    // The disputing party's own "response" is not the other party's answer.
    chain.put_evidence(&d, "ev_ra", A, "response", json!({ "note": "me again" }));
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    assert!(ruler.seen().is_empty(), "the model was not asked");

    // B's response lands. Told to look, the adjudicator rules; the answer
    // does not wait for the model.
    chain.put_evidence(&d, "ev_r", B, "response", json!({ "note": "all ten" }));
    let through = chain.now();
    let (status, v) = answer(api_look(State(app.clone()), Json(LookBody { agreement: d.id.clone() })).await).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "state": "open" })));
    // The last thing a ruling writes is the second party's attestation.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while chain.get(&format!("/u/{JUDGE}/attestations/{B}/"), "agreement:ruled").is_none() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state(&app, &d.id).await, "ruled");

    // The ruling is under the adjudicator's own name, and says what it
    // looked at: the record through that time, and the content opened.
    let ruling = chain.judges(&d, "ruling").expect("ruling on the record");
    assert_eq!(ruling.creator, JUDGE);
    assert_eq!(ruling.value["id"], d.id);
    assert_eq!(ruling.value["outcome"], "payee");
    assert_eq!(ruling.value["considered"], json!({ "through": through, "opened": [hash] }));
    // The reasons are sealed: a party opens them with the terms it holds.
    assert!(ruling.value.get("reasoning").is_none() && ruling.value.get("fee").is_none());
    let plain = opened_by_a_party(&d, &ruling.value).unwrap();
    assert_eq!((plain["reasoning"].as_str(), plain["fee"].as_str()), (Some("opened content matches the terms"), Some("escrow")));

    // The model was given the opened content as the delivery, and the response.
    let seen = ruler.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["opened"], json!([{ "evidence_id": "ev_1", "by": B, "commitment": hash, "matched": true, "content": content }]));
    assert_eq!(seen[0]["response"]["by"], B);
    assert_eq!(seen[0]["response"]["note"], "all ten");
    assert_eq!(seen[0]["response_window_expired_without_response"], false);
    assert_eq!(seen[0]["dispute"], json!({ "by": A, "note": "half" }));
    assert_eq!(seen[0]["terms"], terms());

    // Both parties are attested.
    let b = chain.attestation(B);
    assert_eq!(b, json!({ "contract": d.id, "outcome": "payee", "role": "payee", "disputed_by": A, "responded": true, "reveals_matched": true }));
    let a = chain.attestation(A);
    assert_eq!((a["role"].as_str(), a["outcome"].as_str(), a["disputed_by"].as_str()), (Some("payer"), Some("payee"), Some(A)));

    // A ruled case stays ruled: more looks and more material change nothing.
    let entries = chain.count();
    let (_, v) = answer(api_look(State(app.clone()), Json(LookBody { agreement: d.id.clone() })).await).await;
    assert_eq!(v, json!({ "state": "ruled" }));
    let (_, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!(v["state"], "ruled");
    tick(&app).await;
    assert_eq!((chain.count(), ruler.seen().len()), (entries, 1));
}

/// With no response, the adjudicator rules once the record's time is past
/// the `opened` entry's own time plus its window.
#[tokio::test]
async fn it_rules_when_the_window_passes() {
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    let opened = chain.judges(&d, "opened").unwrap();
    let ends = opened.time.unwrap() + opened.value["window_secs"].as_i64().unwrap();

    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    // The record reaches the end of the window exactly: still not passed.
    chain.set_time(ends);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none(), "a window has passed only once the record is PAST it");
    // One second on, the timer rules.
    chain.set_time(ends + 1);
    tick(&app).await;
    let ruling = chain.judges(&d, "ruling").expect("ruled");
    assert_eq!(ruling.value["outcome"], "payer");
    assert_eq!(ruling.value["considered"], json!({ "through": ends + 1, "opened": [] }));
    let seen = ruler.seen();
    assert_eq!(seen[0]["response"], Value::Null);
    assert_eq!(seen[0]["response_window_expired_without_response"], true);
    assert_eq!(chain.attestation(B)["responded"], false);
    assert_eq!(state(&app, &d.id).await, "ruled");
    assert!(app.cases.open_ids().unwrap().is_empty());
}

/// The window is the one written in the `opened` entry, counted from that
/// entry's time; a later change of configuration does not move it.
#[tokio::test]
async fn the_window_is_the_one_in_the_opened_entry() {
    let (chain, app, _, d) = open_case(payer_wins()).await;
    let opened_at = chain.judges(&d, "opened").unwrap().time.unwrap();
    let mut cfg = (*app.cfg).clone();
    cfg.response_window_secs = 10;
    let app = App { cfg: Arc::new(cfg), ..app };
    chain.set_time(opened_at + 11);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    chain.set_time(opened_at + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_some());
}

/// A delivery whose commitment nobody opened is not delivered: the model is
/// given no content for it, and the ruling says nothing was opened.
#[tokio::test]
async fn a_commitment_nobody_opened_counts_as_not_delivered() {
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    let delivered = json!("the real work");
    let never_opened = content_commitment(&json!("work that stays sealed"));
    chain.put_evidence(&d, "ev_1", B, "delivery", json!({ "commitment": content_commitment(&delivered) }));
    chain.put_evidence(&d, "ev_2", B, "delivery", json!({ "commitment": never_opened }));
    // B answers but opens only the first; a guess at the second is refused.
    let (_, v) = send(&app, &d.id, json!({ "content": delivered })).await;
    assert_eq!(v["matched"], json!(["ev_1"]));
    let (status, _) = send(&app, &d.id, json!({ "content": "not what was committed" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    chain.put_evidence(&d, "ev_r", B, "response", json!({ "note": "both delivered" }));
    tick(&app).await;

    let seen = ruler.seen();
    let opened: Vec<&str> = seen[0]["opened"].as_array().unwrap().iter().map(|o| o["evidence_id"].as_str().unwrap()).collect();
    assert_eq!(opened, vec!["ev_1"], "only what was opened reaches the model as delivered content");
    // The unopened delivery is still in the evidence, as a bare commitment.
    assert!(seen[0]["evidence"].as_array().unwrap().iter().any(|e| e["id"] == "ev_2" && e["object"]["commitment"] == never_opened));
    assert_eq!(chain.judges(&d, "ruling").unwrap().value["considered"]["opened"], json!([content_commitment(&delivered)]));

    // And when nothing at all is opened, nothing is listed.
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    chain.put_evidence(&d, "ev_1", B, "delivery", json!({ "commitment": never_opened }));
    chain.put_evidence(&d, "ev_r", B, "response", json!({ "note": "delivered, trust me" }));
    tick(&app).await;
    assert_eq!(ruler.seen()[0]["opened"], json!([]));
    assert_eq!(chain.judges(&d, "ruling").unwrap().value["considered"]["opened"], json!([]));
    let b = chain.attestation(B);
    assert_eq!((b["responded"].as_bool(), b["reveals_matched"].as_bool()), (Some(true), Some(false)));
}

/// Evidence reaches the model in the record's order, each entry carrying its
/// place in that order (`block`) and the time the record gave it (`time`),
/// which is what the prompt tells the model to judge lateness by. Only the
/// two parties' own entries are evidence, and only those that name this
/// agreement and their own writer. A pending write has neither block nor
/// time: it sorts last and has met no deadline.
#[tokio::test]
async fn evidence_reaches_the_judge_in_record_order_with_times() {
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    // Deliberately not in id order, so passing cannot be an accident of sorting by id.
    chain.put_evidence(&d, "ev_c", B, "delivery", json!({ "at": 1 }));
    chain.put_evidence(&d, "ev_a", A, "acknowledgement", json!({ "at": 2 }));
    chain.put_evidence(&d, "ev_b", B, "delivery", json!({ "at": 3 }));
    // Not evidence: a stranger's entries, an entry that names another
    // agreement, one that names no writer, one that names another writer.
    chain.put(&chain::agreement::evidence_path(&d.id, "z@z.test"), "ev_z", "z@z.test", ev(&d, "z@z.test", "delivery", json!({})));
    chain.put(&chain::agreement::writer_path(&d.id, "z@z.test"), "proposal", "z@z.test", json!({ "junk": true }));
    chain.put(&chain::agreement::evidence_path(&d.id, B), "ev_other", B, json!({ "v": 1, "id": "agr_other", "kind": "delivery", "by": B }));
    chain.put(&chain::agreement::evidence_path(&d.id, B), "ev_anon", B, json!({ "v": 1, "id": d.id, "kind": "delivery" }));
    chain.put(&chain::agreement::evidence_path(&d.id, B), "ev_as_a", B, ev(&d, A, "delivery", json!({})));
    // One submitted and not landed.
    chain.put_pending(&chain::agreement::evidence_path(&d.id, B), "ev_pending", B, ev(&d, B, "delivery", json!({})));

    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    let seen = ruler.seen();
    let evidence = seen[0]["evidence"].as_array().unwrap();
    let ids: Vec<&str> = evidence.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["ev_dispute", "ev_c", "ev_a", "ev_b", "ev_pending"], "record order, pending last");
    assert!(evidence.iter().all(|e| e["by"] == e["object"]["by"]), "attributed to the writer the record names");

    let blocks: Vec<Option<u64>> = evidence.iter().map(|e| e["block"].as_u64()).collect();
    assert!(blocks[..4].windows(2).all(|w| w[0] < w[1]), "landed blocks ascend: {blocks:?}");
    assert_eq!(blocks[4], None, "a pending write carries no block");
    // The record's time rides beside the order, not the writer's own `at`.
    let times: Vec<Option<i64>> = evidence.iter().map(|e| e["time"].as_i64()).collect();
    assert!(times[..4].iter().all(|t| t.is_some_and(|t| t > T0)), "landed entries carry the record's time: {times:?}");
    assert!(times[..4].windows(2).all(|w| w[0] < w[1]), "and it follows the order: {times:?}");
    assert_eq!(times[4], None, "a pending write has no time: it has met no deadline");
    assert_eq!(evidence[4]["confirmed"], false);
}

/// A model answer that does not validate writes nothing; the case stays
/// open and is not put to the model again at once.
#[tokio::test]
async fn a_ruling_that_does_not_validate_is_not_written() {
    let (chain, app, ruler, d) = open_case(json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "10.00" }, "reasoning": "does not sum to the price" })).await;
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    let case = app.cases.get(&d.id).unwrap().unwrap();
    assert_eq!(case.state, "open");
    assert!(case.error.as_deref().unwrap().contains("split"), "{:?}", case.error);
    tick(&app).await;
    assert_eq!(ruler.seen().len(), 1, "a failed ruling waits before it is tried again");
}

/// A stand-in paymaster: records the calls it gets.
struct Stub {
    origin: String,
    hits: Arc<Mutex<Vec<String>>>,
}
impl Stub {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let hits: Arc<Mutex<Vec<String>>> = Default::default();
        let (h1, h2, h3, o) = (hits.clone(), hits.clone(), hits.clone(), origin.clone());
        let router = Router::new()
            .route(
                "/api/agreements/:id/look",
                post(move |Path(id): Path<String>| async move {
                    h1.lock().unwrap().push(format!("look {id}"));
                    Json(json!({ "state": "settled" }))
                }),
            )
            .route(
                "/api/accounts/setup",
                post(move |Json(b): Json<Value>| async move {
                    h2.lock().unwrap().push(format!("setup as {}", b["presentation"].as_str().unwrap_or("?")));
                    Json(json!({ "setup_url": format!("{o}/setup?t=tok1"), "expires_in": 600 }))
                }),
            )
            .route(
                "/setup",
                post(move |Query(q): Query<HashMap<String, String>>, body: String| async move {
                    h3.lock().unwrap().push(format!("form t={} {body}", q.get("t").cloned().unwrap_or_default()));
                    "saved"
                }),
            );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { origin, hits }
    }
    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

/// The paymaster's sealing key, as its listing publishes it.
fn paymaster_seal() -> seal::SealKey {
    seal::SealKey::from_secret([4u8; 64])
}

fn paymaster_listing(origin: &str) -> Value {
    json!({ "v": 1, "identity": PAYMASTER, "origin": origin, "fee": { "amount": "0.50", "currency": "USD" },
        "currencies": ["USD"], "ruling_window_secs": 21600,
        "sealing_key": paymaster_seal().public_b64(), "sealing_scheme": "sealed-mlkem768-v1",
        "conformance": "browserid-pay-paymaster-v2" })
}

/// A ruling entry as a party opens it: with the key derived from the terms.
fn opened_by_a_party(d: &Deal, entry: &Value) -> Result<Value, chain::ruling::Refused> {
    chain::ruling::open(entry, &d.id, chain::ruling::Copy::Parties, &chain::ruling::parties_key(&d.id, &terms()).unwrap())
}

/// Every ruling goes on the record sealed: in public only who won and what
/// was looked at. Both parties (who hold the terms) and the paymaster (with
/// the key in its listing) open the same reasons and amounts; nobody else
/// opens anything.
#[tokio::test]
async fn a_ruling_is_sealed_to_the_parties_and_the_paymaster() {
    let rulings = [
        json!({ "outcome": "payee", "fee": "escrow", "reasoning": "all ten summaries were shown", "late_party": "none", "partial": false }),
        json!({ "outcome": "payer", "fee": "payee", "reasoning": "nothing was shown delivered", "late_party": "payee", "partial": false }),
        json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "fee": "escrow", "reasoning": "six of ten were shown", "late_party": "none", "partial": true }),
    ];
    for model in rulings {
        let (chain, app, _, d) = open_case(model.clone()).await;
        chain.set_time(chain.now() + WINDOW + 1);
        tick(&app).await;
        let entry = chain.judges(&d, "ruling").expect("ruled").value;
        let outcome = model["outcome"].as_str().unwrap();

        // In public: the version, the id, who won, what was looked at, and
        // the sealed part. No reasons, no amounts, no findings.
        let mut keys: Vec<&str> = entry.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["considered", "id", "outcome", "sealed", "v"]);
        assert_eq!((entry["v"].as_u64(), entry["id"].as_str(), entry["outcome"].as_str()), (Some(2), Some(d.id.as_str()), Some(outcome)));
        let public = entry.to_string();
        for secret in [model["reasoning"].as_str().unwrap(), "30.00", "20.00", "late_party", "partial"] {
            assert!(!public.contains(secret), "{secret} is in the clear: {public}");
        }
        assert_eq!(entry["sealed"]["paymaster_key"], paymaster_seal().key_id(), "the ruling names the key it sealed to");
        for party in [A, B] {
            let att = chain.attestation(party).to_string();
            for secret in ["share", "late", "partial", "30.00"] {
                assert!(!att.contains(secret), "{secret} is attested in public: {att}");
            }
        }

        // The paymaster and either party open the same plaintext, and it
        // hashes to the commitment on the record.
        let for_paymaster = chain::ruling::open(&entry, &d.id, chain::ruling::Copy::Paymaster, &paymaster_seal()).unwrap();
        let for_parties = opened_by_a_party(&d, &entry).unwrap();
        assert_eq!(for_paymaster, for_parties);
        assert_eq!(entry["sealed"]["commitment"], chain::terms::hash(&for_parties));
        let mut want = model.clone();
        want["v"] = json!(2);
        want["id"] = json!(d.id);
        want["salt"] = for_parties["salt"].clone();
        assert_eq!(for_parties, want);
        assert_eq!(for_parties["salt"].as_str().unwrap().len(), 43, "32 random bytes");

        // A stranger holds neither the terms nor the paymaster's key; the
        // adjudicator's own sealing key opens neither copy.
        let stranger = chain::ruling::parties_key(&d.id, &json!({ "salt": "guess" })).unwrap();
        for key in [&stranger, app.seal.as_ref()] {
            for copy in [chain::ruling::Copy::Parties, chain::ruling::Copy::Paymaster] {
                assert_eq!(chain::ruling::open(&entry, &d.id, copy, key).unwrap_err().code, "ruling_unreadable");
            }
        }
        // What the adjudicator keeps for a retry is the sealed entry itself.
        assert_eq!(app.cases.get(&d.id).unwrap().unwrap().ruling, Some(entry));
    }
}

/// A ruling the paymaster could not read would move no money, so none is
/// written, and the model is not asked, until the paymaster's own listing
/// carries a sealing key.
#[tokio::test]
async fn no_ruling_until_the_paymaster_lists_a_sealing_key() {
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    let path = chain::listing_path("paymasters", PAYMASTER);
    let mut keyless = paymaster_listing("");
    keyless.as_object_mut().unwrap().remove("sealing_key");
    chain.put(&path, "listing", PAYMASTER, keyless);
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none());
    assert!(ruler.seen().is_empty());
    let case = app.cases.get(&d.id).unwrap().unwrap();
    assert_eq!(case.state, "open");
    assert!(case.error.as_deref().unwrap().contains("sealing key"), "{:?}", case.error);

    // A key in a listing somebody else wrote is not the paymaster's key.
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    chain.put(&path, "listing", "mallory@evil.test", paymaster_listing(""));
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none() && ruler.seen().is_empty());
}

/// A public proposal's terms, salt included, are on the record: a key
/// derived from them is nobody's secret. Its ruling is sealed to the
/// paymaster only.
#[tokio::test]
async fn a_public_proposals_ruling_is_in_the_clear() {
    let chain = FakeChain::new();
    let d = deal_with(|p| {
        p["mode"] = json!("public");
        p["terms"] = terms();
        p.as_object_mut().unwrap().remove("commitment");
    });
    chain.put_agreement(&d);
    chain.put_committed(&d);
    chain.put_evidence(&d, "ev_dispute", B, "dispute", json!({}));
    let (app, _) = app(chain.clone(), payer_wins());
    assert_eq!(state(&app, &d.id).await, "open");
    chain.set_time(chain.judges(&d, "opened").unwrap().time.unwrap() + WINDOW + 1);
    tick(&app).await;
    // Its terms are on the record, so there is nothing to seal the reasons
    // from: everyone reads them, the paymaster included.
    let entry = chain.judges(&d, "ruling").expect("ruled").value;
    assert!(!chain::ruling::is_sealed(&entry) && entry.get("salt").is_none(), "{entry}");
    assert_eq!((entry["v"].clone(), entry["outcome"].clone(), entry["reasoning"].clone()), (json!(1), json!("payer"), json!("nothing shown delivered")));
    assert!(entry["considered"]["through"].is_i64());
}

/// After the ruling the adjudicator tells the paymaster to look, at the
/// origin in the paymaster's own listing. It sends no ruling and no
/// sign-in: the paymaster reads the ruling from the record.
#[tokio::test]
async fn after_a_ruling_it_tells_the_paymaster_to_look() {
    let stub = Stub::start().await;
    let (chain, app, _, d) = open_case(payer_wins()).await;
    // The paymaster's listing gives no origin yet: nobody is called.
    let path = chain::listing_path("paymasters", PAYMASTER);
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_some());
    assert!(!app.cases.get(&d.id).unwrap().unwrap().told_paymaster);
    // A listing for the paymaster's identity that somebody else wrote is
    // not the paymaster's listing.
    chain.put(&path, "listing", "mallory@evil.test", paymaster_listing(&stub.origin));
    tick(&app).await;
    assert!(stub.hits().is_empty(), "nobody is called on a stranger's say-so");
    assert!(!app.cases.get(&d.id).unwrap().unwrap().told_paymaster);

    // The paymaster's own listing gives the origin: the timer follows up.
    chain.put(&path, "listing", PAYMASTER, paymaster_listing(&stub.origin));
    tick(&app).await;
    assert_eq!(stub.hits(), vec![format!("look {}", d.id)]);
    assert!(app.cases.get(&d.id).unwrap().unwrap().told_paymaster);
    // Once told, it is not told again.
    tick(&app).await;
    assert_eq!(stub.hits().len(), 1);

    // With the listing in place the call follows the ruling directly.
    let (chain, app, _, d) = open_case(payer_wins()).await;
    chain.put(&path, "listing", PAYMASTER, paymaster_listing(&stub.origin));
    chain.put_evidence(&d, "ev_r", B, "response", json!({ "note": "nothing to add" }));
    tick(&app).await;
    assert_eq!(stub.hits().len(), 2);
    assert!(app.cases.get(&d.id).unwrap().unwrap().told_paymaster);
}

/// The paymaster may replace the adjudicator. Whoever its `adjudicator`
/// entry names is the adjudicator from then on: the new one is sent the
/// terms and opens like the original, and the original stands down.
#[tokio::test]
async fn a_replacement_adjudicator_opens_and_the_replaced_one_stands_down() {
    // Named by the paymaster's entry, not by the proposal.
    let chain = FakeChain::new();
    let d = deal_with(|p| p["adjudicator"] = json!("first@judge.test"));
    chain.put_agreement(&d);
    chain.put_committed(&d);
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({}));
    let (app, ruler) = app(chain.clone(), payer_wins());
    let (status, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::FORBIDDEN, Some("wrong_adjudicator")));
    assert_eq!(state(&app, &d.id).await, "none");
    // Only the paymaster's own entry replaces anybody.
    let replaced = json!({ "v": 1, "id": d.id, "from": "first@judge.test", "to": JUDGE });
    chain.put(&chain::agreement::writer_path(&d.id, "z@z.test"), "adjudicator", "z@z.test", replaced.clone());
    let (status, _) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    chain.put(&chain::agreement::writer_path(&d.id, PAYMASTER), "adjudicator", PAYMASTER, replaced);
    let (status, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v), (StatusCode::OK, json!({ "matched": ["terms"], "state": "open" })));
    let opened = chain.judges(&d, "opened").expect("the replacement writes its own opened");
    chain.set_time(opened.time.unwrap() + WINDOW + 1);
    tick(&app).await;
    assert_eq!(chain.judges(&d, "ruling").unwrap().value["outcome"], "payer");
    assert_eq!(ruler.seen().len(), 1);

    // Named by the proposal, then replaced while the case is open.
    let (chain, app, ruler, d) = open_case(payer_wins()).await;
    chain.put(&chain::agreement::writer_path(&d.id, PAYMASTER), "adjudicator", PAYMASTER, json!({ "v": 1, "id": d.id, "from": JUDGE, "to": "second@judge.test" }));
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    assert!(chain.judges(&d, "ruling").is_none(), "it is no longer this adjudicator's to rule");
    assert!(ruler.seen().is_empty());
    assert_eq!(state(&app, &d.id).await, "none");
    assert!(app.cases.open_ids().unwrap().is_empty());
    let (status, _) = send(&app, &d.id, json!({ "content": "anything" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// To be paid at a paymaster the adjudicator signs in there as itself, asks
/// for a setup link and posts the form with `payout=on`. A paymaster that
/// cannot be reached is left for the next try.
#[tokio::test]
async fn it_sets_its_account_up_to_be_paid_at_each_paymaster() {
    let stub = Stub::start().await;
    let down = "http://127.0.0.1:1".to_string();
    let (app, _) = app_with(FakeChain::new(), payer_wins(), vec![down.clone(), stub.origin.clone()]);
    paymaster::set_up_everywhere(&app).await;
    assert_eq!(stub.hits(), vec![format!("setup as {JUDGE} for {}", stub.origin), "form t=tok1 payout=on".to_string()]);
    assert!(app.set_up_at.lock().unwrap().contains(&stub.origin));
    assert!(!app.set_up_at.lock().unwrap().contains(&down));
    // The retry goes only to the one still missing.
    paymaster::set_up_everywhere(&app).await;
    assert_eq!(stub.hits().len(), 2);
}

/// The listing on the record and the document at
/// `/.well-known/adjudicator` are the same.
#[tokio::test]
async fn the_well_known_document_is_the_listing() {
    let (app, _) = app(FakeChain::new(), payer_wins());
    let (status, v) = answer(well_known(State(app.clone())).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v, listing(&app, JUDGE));
    assert_eq!(v, json!({ "v": 1, "identity": JUDGE, "origin": ORIGIN, "price": { "amount": "5.00", "currency": "USD" },
        "sealing_key": app.seal.public_b64(), "sealing_scheme": "sealed-mlkem768-v1",
        "response_window_secs": WINDOW, "conformance": "browserid-pay-adjudicator-v2" }));
}

/// Over HTTP: the two calls need no sign-in, oversized material is turned
/// away, and the routes that took a caller's presentation are gone.
#[tokio::test]
async fn the_routes_as_served() {
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    let (app, _) = app(chain, payer_wins());
    let key = app.seal.public_b64();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let r = http.post(format!("{origin}/api/look")).json(&json!({ "agreement": d.id })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "state": "none" }));
    let r = http.post(format!("{origin}/api/look")).json(&json!({ "agreement": "agr_short" })).send().await.unwrap();
    assert_eq!(r.status(), 400);

    let sealed = seal::seal_to(&key, &serde_json::to_vec(&json!({ "terms": terms() })).unwrap()).unwrap();
    let r = http.post(format!("{origin}/api/material")).json(&json!({ "agreement": d.id, "sealed": sealed })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "matched": ["terms"], "state": "waiting" }));
    let r = http.post(format!("{origin}/api/material")).json(&json!({ "agreement": d.id, "sealed": "A".repeat(MATERIAL_MAX_BYTES) })).send().await.unwrap();
    assert_eq!(r.status(), 413);

    let r = http.get(format!("{origin}/.well-known/adjudicator")).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["identity"], JUDGE);
    for gone in ["/api/dispute", &format!("/api/cases/{}/respond", d.id), &format!("/api/cases/{}/deliver", d.id)] {
        assert_eq!(http.post(format!("{origin}{gone}")).json(&json!({})).send().await.unwrap().status(), 404, "{gone}");
    }
    for gone in ["/api/cases?party=a@x.test".to_string(), format!("/api/cases/{}", d.id)] {
        assert_eq!(http.get(format!("{origin}{gone}")).send().await.unwrap().status(), 404, "{gone}");
    }
}

/// On a private agreement a party's note is sealed to the parties' key; the
/// adjudicator holds the terms, so it opens the claim and the response and
/// the model reads them, not the boxes.
#[tokio::test]
async fn sealed_notes_reach_the_model_opened() {
    use sha2::Digest;
    let sealed = |d: &Deal, note: &str| {
        let bytes = chain::terms::canonical(&json!({ "note": note, "salt": "c2FsdA" }));
        let key = chain::ruling::parties_key(&d.id, &terms()).unwrap();
        json!({ "note_sealed": {
            "scheme": chain::seal::SCHEME,
            "commitment": format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes.as_bytes()))),
            "parties": chain::seal::seal_to(&key.public_b64(), bytes.as_bytes()).unwrap(),
        } })
    };
    let chain = FakeChain::new();
    let d = deal();
    chain.put_agreement(&d);
    chain.put_committed(&d);
    chain.put_evidence(&d, "ev_dispute", A, "dispute", sealed(&d, "only half arrived"));
    let (app, ruler) = app(chain.clone(), payer_wins());
    let (status, v) = send(&app, &d.id, json!({ "terms": terms() })).await;
    assert_eq!((status, v["state"].as_str()), (StatusCode::OK, Some("open")), "{v}");
    chain.put_evidence(&d, "ev_r", B, "response", sealed(&d, "all of it arrived"));
    tick(&app).await;
    let seen = ruler.seen();
    assert_eq!(seen[0]["dispute"]["note"], json!("only half arrived"), "{}", seen[0]);
    assert_eq!(seen[0]["response"]["note"], json!("all of it arrived"));
    let text = seen[0].to_string();
    assert!(!text.contains("note_sealed") && text.contains("only half arrived"));
}

fn terms_v2() -> Value {
    json!({ "v": 2, "salt": "s", "money_salt": "m", "price": { "amount": "50.00", "currency": "USD" }, "obligations": [],
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" }, "payment": "on_completion",
        "schedule": { "deliver_secs": 21600, "review_secs": 21600, "max_revisions": 2 } })
}

/// A v2 deal: A pays B on completion.
fn deal_v2() -> Deal {
    let proposal = json!({ "v": 2, "mode": "commitment", "commitment": commitment(&terms_v2()),
        "parties": { "proposer": A, "acceptor": B }, "roles": { "payer": A, "payee": B },
        "adjudicator": JUDGE, "paymaster": PAYMASTER,
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" }, "payment": "on_completion",
        "schedule": terms_v2()["schedule"].clone(), "expires_at": 1_900_000_000 });
    let id = chain::agreement::agreement_id(&proposal);
    Deal { proposal, id }
}

impl FakeChain {
    fn put_paymasters(&self, d: &Deal, entry: &str, more: Value) {
        let mut v = json!({ "v": 2, "id": d.id });
        for (k, x) in more.as_object().cloned().unwrap_or_default() {
            v[k] = x;
        }
        self.put(&chain::agreement::writer_path(&d.id, PAYMASTER), entry, PAYMASTER, v);
    }
}

/// The money and the payment schedule go in the money part of v2 terms.
#[test]
fn v2_terms_put_payment_and_schedule_in_the_money_part() {
    let money = chain::terms::money_part(&terms_v2());
    assert_eq!(money["payment"], "on_completion");
    assert_eq!(money["schedule"]["max_revisions"], 2);
    let rest = chain::terms::rest_part(&terms_v2());
    assert!(rest.get("payment").is_none() && rest.get("schedule").is_none() && rest.get("money_salt").is_none());
}

/// A v2 case opens on the paymaster's `approved`, not `committed`: on a
/// dispute ordered after the approval, and only while no `paid` came first.
#[tokio::test]
async fn a_v2_case_opens_on_the_paymasters_approved() {
    let chain = FakeChain::new();
    let d = deal_v2();
    chain.put_agreement(&d);
    // A dispute before the approval is not one the deal's clock knows.
    chain.put_evidence(&d, "ev_early", A, "dispute", json!({}));
    let (app, _) = app(chain.clone(), payer_wins());
    let (_, v) = send(&app, &d.id, json!({ "terms": terms_v2() })).await;
    assert_eq!(v["state"], "waiting");
    // Escrow's `committed` means nothing to a v2 deal.
    chain.put_committed(&d);
    assert_eq!(state(&app, &d.id).await, "waiting");
    // Approved, not landed yet.
    chain.put_pending(&chain::agreement::writer_path(&d.id, PAYMASTER), "approved", PAYMASTER, json!({ "v": 2, "id": d.id, "held": false }));
    assert_eq!(state(&app, &d.id).await, "waiting");
    chain.put_paymasters(&d, "approved", json!({ "held": false }));
    assert_eq!(state(&app, &d.id).await, "waiting", "the only dispute came before the approval");
    chain.put_evidence(&d, "ev_dispute", B, "dispute", json!({}));
    assert_eq!(state(&app, &d.id).await, "open");
    assert_eq!(chain.judges(&d, "opened").unwrap().value, json!({ "v": 1, "id": d.id, "window_secs": WINDOW }));

    // Paid before any dispute: the deal is over and nobody is heard.
    let chain = FakeChain::new();
    let d = deal_v2();
    chain.put_agreement(&d);
    chain.put_paymasters(&d, "approved", json!({ "held": false }));
    chain.put_paymasters(&d, "paid", json!({ "accepted": "silence", "late": false }));
    chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({}));
    let (app2, _) = self::app(chain.clone(), payer_wins());
    let (_, v) = send(&app2, &d.id, json!({ "terms": terms_v2() })).await;
    assert_eq!(v["state"], "waiting");
    assert!(chain.judges(&d, "opened").is_none());
}

/// A v2 ruling is the sealed v2 plaintext with `fee` naming the side ruled
/// against (on a split, the side that gets less), whatever the model said;
/// the model is told about paying at completion, not escrow.
#[tokio::test]
async fn a_v2_ruling_puts_the_fee_on_the_losing_side() {
    let cases = [
        (json!({ "outcome": "payee", "fee": "escrow", "reasoning": "delivered" }), "payer"),
        (json!({ "outcome": "payer", "fee": "escrow", "reasoning": "nothing shown" }), "payee"),
        (json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "fee": "payee", "reasoning": "most" }), "payer"),
        (json!({ "outcome": "split", "split": { "payee": "10.00", "payer": "40.00" }, "fee": "payer", "reasoning": "little" }), "payee"),
    ];
    for (model, fee) in cases {
        let chain = FakeChain::new();
        let d = deal_v2();
        chain.put_agreement(&d);
        chain.put_paymasters(&d, "approved", json!({ "held": false }));
        let approved_at = chain.now();
        chain.put_evidence(&d, "ev_dispute", A, "dispute", json!({}));
        let (app, ruler) = app(chain.clone(), model.clone());
        let (_, v) = send(&app, &d.id, json!({ "terms": terms_v2() })).await;
        assert_eq!(v["state"], "open");
        chain.set_time(chain.now() + WINDOW + 1);
        tick(&app).await;
        let entry = chain.judges(&d, "ruling").expect("ruled").value;
        assert_eq!((entry["v"].as_u64(), entry["outcome"].as_str()), (Some(2), model["outcome"].as_str()));
        let key = chain::ruling::parties_key(&d.id, &terms_v2()).unwrap();
        let plain = chain::ruling::open(&entry, &d.id, chain::ruling::Copy::Parties, &key).unwrap();
        assert_eq!(plain["fee"], fee, "{model}");
        assert_eq!(plain["split"], model["split"]);
        let seen = ruler.seen();
        assert_eq!(seen[0]["approved_at"], approved_at);
        let prompt = &ruler.prompts.lock().unwrap()[0];
        assert!(prompt.contains("Nothing was held in escrow") && prompt.contains("review_secs") && prompt.contains("max_revisions"), "{prompt}");
        assert!(!prompt.contains("escrowed"), "{prompt}");
    }

    // A v1 case keeps its escrow prompt and the model's fee.
    let (chain, app, ruler, d) = open_case(json!({ "outcome": "payee", "fee": "escrow", "reasoning": "delivered" })).await;
    chain.set_time(chain.now() + WINDOW + 1);
    tick(&app).await;
    let entry = chain.judges(&d, "ruling").expect("ruled").value;
    assert_eq!(opened_by_a_party(&d, &entry).unwrap()["fee"], "escrow");
    assert!(ruler.prompts.lock().unwrap()[0].contains("escrowed"));
    assert!(ruler.seen()[0].get("approved_at").is_none());
}
