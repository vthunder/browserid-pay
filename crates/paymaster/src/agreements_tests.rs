use super::*;
use crate::accounts::{flags, set_flags};
use crate::config::Config;
use crate::grant::{COMMIT_SCOPE, SETUP_SCOPE};
use browserid_core::device::{AccessCert, Binding, Cap, DeviceCert, Holder, HolderMatcher, Purpose, ScopeEntry, ScopeParams, Warrant};
use browserid_core::{Assertion, KeyPair, StatusRef};
use chrono::Duration;
use std::sync::{Arc, Mutex};

pub(crate) const ORIGIN: &str = "https://pay.test";
pub(crate) const ISSUER: &str = "idp.test";
/// This paymaster's identity on the record.
pub(crate) const ME: &str = "paymaster@dsp.test";
/// The two agents, and the people they act for.
pub(crate) const ALICE: &str = "alice+agent@x.test";
pub(crate) const BOB: &str = "bob+agent@y.test";
pub(crate) const ALICE_PERSON: &str = "alice@x.test";
pub(crate) const BOB_PERSON: &str = "bob@y.test";
/// The manager holding Alice's grant.
pub(crate) const MANAGER: &str = "manager@dulybound.test";
pub(crate) const JUDGE: &str = "judge@dsp.test";
pub(crate) const FUND: &str = "fund@dsp.test";
/// The ruling window the tests run with.
pub(crate) const WINDOW: i64 = 6 * 3600;
/// Where every fake record's clock starts.
pub(crate) const T0: i64 = 1_800_000_000;
pub(crate) const REST_HASH: &str = "sha256:rest";

pub(crate) fn cfg(issuer_kp: &KeyPair) -> Config {
    Config {
        port: 0, origin: ORIGIN.into(), database_path: ":memory:".into(), admin_token: "t".into(),
        broker: "https://idp.test".into(), accepted_fallbacks: vec![ISSUER.into()],
        dev: true, trust_issuers: vec![(ISSUER.into(), issuer_kp.public_key().to_typed())], currency: "USD".into(),
        data_dir: String::new(), chain_audience: String::new(), handle: String::new(), fee: "0.50".into(), name: "Paymaster".into(), daemon: String::new(), repo: String::new(),
        ruling_window_secs: WINDOW,
        test_credit: true, test_credit_max_minor: 50_000, test_credit_ceiling_minor: 100_000,
        hold_secs: 604_800, card_fee_fixed: "0.00".into(), card_fee_bps: 0, deal_limit_base: "100.00".into(),
    }
}

/// The iat every test warrant carries unless a test says otherwise, fixed
/// once per test binary. `/api/pay` anchors a warrant's cap window at the
/// presented warrant's iat, so minting with `now` let the window move
/// whenever a second ticked between two cap-checked operations on the same
/// status idx (j5g7).
pub(crate) fn test_iat() -> i64 {
    static IAT: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *IAT.get_or_init(|| chrono::Utc::now().timestamp())
}

/// `Warrant::create_v2`, re-signed with iat pinned to [`test_iat`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn pinned_warrant(grantor: &str, grantee: &str, holder: &str, audience: &str, scopes: Vec<ScopeEntry>, validity: Duration, config_kp: &KeyPair, idx: u64) -> Warrant {
    warrant_issued_at(grantor, grantee, holder, audience, scopes, validity, config_kp, idx, test_iat())
}

/// The same, issued at an explicit `iat` (a re-issue).
#[allow(clippy::too_many_arguments)]
pub(crate) fn warrant_issued_at(grantor: &str, grantee: &str, holder: &str, audience: &str, scopes: Vec<ScopeEntry>, validity: Duration, config_kp: &KeyPair, idx: u64, iat: i64) -> Warrant {
    let minted = Warrant::create_v2(grantor, grantee, Binding::Holder { matcher: HolderMatcher::new(holder).unwrap() }, audience, scopes, validity, config_kp, StatusRef { uri: "https://idp.test/status".into(), idx }).unwrap();
    let mut claims = minted.claims().clone();
    claims.iat = iat;
    claims.exp = claims.iat + validity.num_seconds();
    Warrant::from_claims(claims, config_kp).unwrap()
}

/// A presentation for this paymaster's origin: `grantor` lets `grantee` act
/// with `scopes`. The same identity in both places is that identity signed
/// in as itself.
pub(crate) fn presentation(issuer_kp: &KeyPair, grantor: &str, grantee: &str, scopes: Vec<ScopeEntry>, idx: u64) -> String {
    presentation_to(issuer_kp, grantor, grantee, ORIGIN, scopes, idx, test_iat())
}

fn presentation_to(issuer_kp: &KeyPair, grantor: &str, grantee: &str, audience: &str, scopes: Vec<ScopeEntry>, idx: u64, iat: i64) -> String {
    let holder = "ag.k1";
    let access_kp = KeyPair::generate();
    let config_kp = KeyPair::generate();
    let access_cert = AccessCert::create(ISSUER, grantee, Holder::new(holder).unwrap(), &access_kp.public_key(), Duration::hours(1), issuer_kp, None).unwrap();
    let config_cert = DeviceCert::create(ISSUER, &config_kp.public_key(), Purpose::Authorization, Holder::new("br.main").unwrap(), vec![grantor.to_string()], Duration::days(90), issuer_kp, None).unwrap();
    let warrant = warrant_issued_at(grantor, grantee, holder, audience, scopes, Duration::days(30), &config_kp, idx, iat);
    let assertion = Assertion::create(audience, Duration::minutes(5), &access_kp).unwrap();
    format!("{}~{}~{}~{}", access_cert.encoded(), assertion.encoded(), warrant.encoded(), config_cert.encoded())
}

/// A managed agent's presentation for this paymaster's origin, seven objects:
/// `owner` granted `manager` `manage:agents` and `scopes` (status `idx`), the
/// registry registered `agent` under that grant, and the manager signed an
/// agent record passing `scopes` on unchanged.
pub(crate) fn chained_presentation(issuer_kp: &KeyPair, owner: &str, manager: &str, agent: &str, scopes: Vec<ScopeEntry>, idx: u64) -> String {
    use browserid_core::chain::{AgentRecord, AgentRegistration, ChainLink, ChainPresentation, MANAGE_AGENTS};
    let (agent_holder, manager_holder) = ("ag.k1", "br.manager");
    let (access_kp, owner_kp, manager_kp) = (KeyPair::generate(), KeyPair::generate(), KeyPair::generate());
    let config_cert = |kp: &KeyPair, holder: &str, who: &str| {
        DeviceCert::create(ISSUER, &kp.public_key(), Purpose::Authorization, Holder::new(holder).unwrap(), vec![who.to_string()], Duration::days(90), issuer_kp, None).unwrap()
    };
    let mut granted = vec![ScopeEntry::Bare(MANAGE_AGENTS.into())];
    granted.extend(scopes.clone());
    let warrant = pinned_warrant(owner, manager, manager_holder, ORIGIN, granted, Duration::days(30), &owner_kp, idx);
    let registration = AgentRegistration::create(ISSUER, owner, manager, agent, StatusRef { uri: "https://idp.test/status".into(), idx: idx + 10_000 }, issuer_kp).unwrap();
    let record = AgentRecord::create(&warrant, &registration, HolderMatcher::new(agent_holder).unwrap(), scopes, Duration::hours(24), &manager_kp).unwrap();
    ChainPresentation {
        access_cert: AccessCert::create(ISSUER, agent, Holder::new(agent_holder).unwrap(), &access_kp.public_key(), Duration::hours(1), issuer_kp, None).unwrap(),
        assertion: Assertion::create(ORIGIN, Duration::minutes(5), &access_kp).unwrap(),
        links: vec![ChainLink { record, config_cert: config_cert(&manager_kp, manager_holder, manager), registration }],
        warrant,
        config_cert: config_cert(&owner_kp, "br.main", owner),
    }
    .encode()
}

/// `pay:commit` with a ceiling.
pub(crate) fn commit_scope(amount: &str, window: Option<&str>) -> ScopeEntry {
    capped(amount, "USD", window)
}

fn capped(amount: &str, currency: &str, window: Option<&str>) -> ScopeEntry {
    ScopeEntry::Parameterized(ScopeParams {
        scope: COMMIT_SCOPE.into(), mode: None,
        cap: Some(Cap { amount: amount.into(), currency: currency.into(), window: window.map(String::from) }),
        counterparties: None, max_duration: None, min_reputation: None,
    })
}

/// A record the tests can put entries on. Positions increase with every
/// entry, so the record's order in tests is real, not incidental. The clock
/// is the record's current time, which `now()` reports and every confirmed
/// entry is stamped with.
pub(crate) struct FakeChain {
    objs: Mutex<Vec<ObjectView>>,
    clock: Mutex<i64>,
}
impl Default for FakeChain {
    fn default() -> Self {
        Self { objs: Default::default(), clock: Mutex::new(T0) }
    }
}
impl FakeChain {
    /// Put the record's clock at `secs` after its start.
    pub(crate) fn set(&self, secs: i64) {
        *self.clock.lock().unwrap() = T0 + secs;
    }
    /// Let `secs` pass on the record.
    pub(crate) fn advance(&self, secs: i64) {
        *self.clock.lock().unwrap() += secs;
    }
    pub(crate) fn push(&self, path: &str, id: &str, creator: &str, grantor: Option<&str>, value: Value, confirmed: bool) {
        let time = *self.clock.lock().unwrap();
        let mut objs = self.objs.lock().unwrap();
        let block = objs.iter().filter_map(|o| o.block).max().unwrap_or(99) + 1;
        objs.push(ObjectView {
            path: path.into(), id: id.into(), creator: creator.into(), grantor: grantor.map(String::from), value,
            confirmed, block: confirmed.then_some(block), time: confirmed.then_some(time),
            position: None,
        });
    }
    /// A confirmed entry its writer wrote in its own name.
    pub(crate) fn put(&self, path: &str, id: &str, creator: &str, value: Value) {
        self.push(path, id, creator, None, value, true);
    }
    /// A confirmed entry an agent wrote under `grantor`'s grant.
    pub(crate) fn put_for(&self, path: &str, id: &str, creator: &str, grantor: &str, value: Value) {
        self.push(path, id, creator, Some(grantor), value, true);
    }
    /// An entry the record has not confirmed yet.
    pub(crate) fn pending(&self, path: &str, id: &str, creator: &str, value: Value) {
        self.push(path, id, creator, None, value, false);
    }
    pub(crate) fn remove(&self, path: &str, id: &str) {
        self.objs.lock().unwrap().retain(|o| !(o.path == path && o.id == id));
    }
    pub(crate) fn count(&self, path: &str, id: &str) -> usize {
        self.objs.lock().unwrap().iter().filter(|o| o.path == path && o.id == id).count()
    }
    pub(crate) fn entry(&self, path: &str, id: &str) -> Option<Value> {
        self.objs.lock().unwrap().iter().rev().find(|o| o.path == path && o.id == id).map(|o| o.value.clone())
    }
}
#[async_trait::async_trait]
impl ChainReader for FakeChain {
    async fn now(&self) -> anyhow::Result<i64> {
        Ok(*self.clock.lock().unwrap())
    }
    /// The newest entry at a place: a later write replaces an earlier one.
    async fn get_object(&self, path: &str, id: &str) -> anyhow::Result<Option<ObjectView>> {
        Ok(self.objs.lock().unwrap().iter().rev().find(|o| o.path == path && o.id == id).cloned())
    }
    async fn list_prefix(&self, prefix: &str) -> anyhow::Result<Vec<ObjectView>> {
        Ok(self.objs.lock().unwrap().iter().filter(|o| o.path.starts_with(prefix)).cloned().collect())
    }
}

/// A record that serves its entries but cannot say what time it is.
pub(crate) struct NoClock<'a>(pub &'a FakeChain);
#[async_trait::async_trait]
impl ChainReader for NoClock<'_> {
    async fn now(&self) -> anyhow::Result<i64> {
        anyhow::bail!("no record time")
    }
    async fn get_object(&self, path: &str, id: &str) -> anyhow::Result<Option<ObjectView>> {
        self.0.get_object(path, id).await
    }
    async fn list_prefix(&self, prefix: &str) -> anyhow::Result<Vec<ObjectView>> {
        self.0.list_prefix(prefix).await
    }
}

/// A record nobody may read: any read fails the test.
struct Untouchable;
#[async_trait::async_trait]
impl ChainReader for Untouchable {
    async fn now(&self) -> anyhow::Result<i64> {
        panic!("the record was read")
    }
    async fn get_object(&self, _: &str, _: &str) -> anyhow::Result<Option<ObjectView>> {
        panic!("the record was read")
    }
    async fn list_prefix(&self, _: &str) -> anyhow::Result<Vec<ObjectView>> {
        panic!("the record was read")
    }
}

/// A publisher that writes the paymaster's entries onto the fake record, as
/// the real one does through the daemon, and keeps the attestations.
pub(crate) struct OnRecord {
    pub chain: Arc<FakeChain>,
    /// (subject, detailed outcome) for each attestation.
    pub attested: Mutex<Vec<(String, String)>>,
    /// (subject, kind, value) for each agreement-v2 attestation.
    pub attestations: Mutex<Vec<(String, String, Value)>>,
}
#[async_trait::async_trait]
impl Publisher for OnRecord {
    async fn committed(&self, id: &str) {
        self.chain.put(&record::writer_path(id, ME), "committed", ME, json!({ "v": 1, "id": id }));
    }
    async fn settled(&self, id: &str, outcome: &str) {
        self.chain.put(&record::writer_path(id, ME), "settled", ME, json!({ "v": 1, "id": id, "outcome": outcome }));
    }
    async fn attest_settled(&self, _: &str, parties: (&str, &str), outcome: &str, _: i64, _: &str) {
        let mut a = self.attested.lock().unwrap();
        a.push((parties.0.into(), outcome.into()));
        a.push((parties.1.into(), outcome.into()));
    }
    async fn adjudicator_replaced(&self, id: &str, from: &str, to: &str) {
        self.chain.put(&record::writer_path(id, ME), "adjudicator", ME, json!({ "v": 1, "id": id, "from": from, "to": to }));
    }
    async fn entry(&self, id: &str, entry: &str, payload: Value) {
        self.chain.put(&record::writer_path(id, ME), entry, ME, payload);
    }
    async fn attest(&self, subject: &str, kind: &str, value: Value) {
        self.attestations.lock().unwrap().push((subject.into(), kind.into(), value));
    }
}

/// [`commit`] with the record's clock `secs` after its start.
async fn commit_at(s: &Setup, cx: &Ctx<'_>, req: CommitRequest, secs: i64) -> Result<Agreement, Refusal> {
    s.chain.set(secs);
    commit(cx, req).await
}

pub(crate) struct Setup {
    pub issuer: KeyPair,
    pub db: Db,
    pub verify: Verify,
    pub chain: Arc<FakeChain>,
    pub publisher: OnRecord,
    /// The paymaster's sealing key.
    pub seal: chain::seal::SealKey,
    /// Ctx settings agreement-v2 tests change.
    pub hold_secs: i64,
    pub card_fee: (i64, i64),
}

/// Alice has 1000.00 of test credit and pays from her account; Bob, the
/// adjudicator and the contribution fund can be paid.
pub(crate) fn setup() -> Setup {
    let issuer = KeyPair::generate();
    let cfg = cfg(&issuer);
    let db = Db::open(":memory:").unwrap();
    db.with(|c| schema(c)).unwrap();
    db.with(|c| crate::deals::schema(c)).unwrap();
    db.with(|c| Db::adjust(c, ALICE_PERSON, "USD", 100_000, "credit", None)).unwrap();
    db.with(|c| {
        set_flags(c, ALICE_PERSON, "USD", Some(true), None)?;
        for who in [BOB_PERSON, JUDGE, FUND] {
            set_flags(c, who, "USD", None, Some(true))?;
        }
        Ok(())
    })
    .unwrap();
    let verify = Verify::new(&cfg).unwrap();
    let chain = Arc::new(FakeChain::default());
    Setup { issuer, db, verify, publisher: OnRecord { chain: chain.clone(), attested: Default::default(), attestations: Default::default() }, chain, seal: chain::seal::SealKey::from_secret([8u8; 64]), hold_secs: 604_800, card_fee: (0, 0) }
}

impl Setup {
    pub(crate) fn cx(&self) -> Ctx<'_> {
        self.cx_reading(self.chain.as_ref())
    }
    /// The same paymaster reading another record.
    pub(crate) fn cx_reading<'a>(&'a self, reader: &'a dyn ChainReader) -> Ctx<'a> {
        Ctx { verify: &self.verify, db: &self.db, publisher: &self.publisher, reader, identity: ME, currency: "USD", fee_minor: 50, ruling_window_secs: WINDOW, seal: &self.seal,
            hold_secs: self.hold_secs, card_fee_fixed_minor: self.card_fee.0, card_fee_bps: self.card_fee.1, deal_limit_base_minor: 10_000 }
    }
    /// The grant Alice gave her manager: a ceiling of 1000.00 every 30 days.
    pub(crate) fn grant(&self) -> String {
        self.grant_with(vec![ScopeEntry::Bare(SETUP_SCOPE.into()), commit_scope("1000.00", Some("P30D"))])
    }
    pub(crate) fn grant_with(&self, scopes: Vec<ScopeEntry>) -> String {
        presentation(&self.issuer, ALICE_PERSON, MANAGER, scopes, 1)
    }
    /// Put the usual pair on the record: Alice's agent proposed, Bob's agent
    /// accepted, each under its own person's grant. Returns the id.
    pub(crate) fn agree(&self, tag: &str) -> String {
        self.agree_on(proposal(tag))
    }
    pub(crate) fn agree_on(&self, proposal: Value) -> String {
        let id = record::agreement_id(&proposal);
        self.chain.put_for(&record::writer_path(&id, ALICE), "proposal", ALICE, ALICE_PERSON, proposal);
        self.chain.put_for(&record::writer_path(&id, BOB), "acceptance", BOB, BOB_PERSON, json!({ "v": 1, "id": id }));
        id
    }
    /// Agree and commit the usual agreement named `tag`.
    pub(crate) async fn committed(&self, tag: &str) -> String {
        let id = self.agree(tag);
        commit(&self.cx(), request(&self.grant(), tag)).await.unwrap_or_else(|e| panic!("{tag}: {} {:?}", e.error, e.detail));
        id
    }
    /// A party's evidence entry of `kind`, as its agent writes it.
    pub(crate) fn evidence(&self, id: &str, eid: &str, who: &str, kind: &str) {
        self.evidence_with(id, eid, who, json!({ "kind": kind }));
    }
    pub(crate) fn evidence_with(&self, id: &str, eid: &str, who: &str, mut value: Value) {
        value["v"] = json!(1);
        value["id"] = json!(id);
        value["by"] = json!(who);
        let person = if who == ALICE { ALICE_PERSON } else { BOB_PERSON };
        self.chain.put_for(&record::evidence_path(id, who), eid, who, person, value);
    }
    /// A ruling at `by`'s own place in the agreement.
    pub(crate) fn ruling(&self, id: &str, by: &str, mut ruling: Value) {
        ruling["v"] = json!(1);
        ruling["id"] = json!(id);
        self.chain.put(&record::writer_path(id, by), "ruling", by, ruling);
    }
    /// A sealed ruling (`v: 2`) at `by`'s own place: `plain` is what the
    /// adjudicator decided, sealed to this paymaster's key and to the
    /// parties'; only the outcome is in the clear.
    pub(crate) fn sealed_ruling(&self, id: &str, by: &str, plain: Value) {
        self.chain.put(&record::writer_path(id, by), "ruling", by, self.seal_ruling(id, plain));
    }
    pub(crate) fn seal_ruling(&self, id: &str, mut plain: Value) -> Value {
        plain["v"] = json!(2);
        plain["id"] = json!(id);
        plain["salt"] = json!("c2FsdC1mb3ItdGhlLXJ1bGluZw");
        let parties = chain::ruling::parties_key(id, &json!({ "salt": "the terms' salt" }));
        chain::ruling::compose(&plain, &json!({ "through": 1, "opened": [] }), parties.as_ref(), &self.seal.public_b64()).unwrap()
    }
    pub(crate) async fn look(&self, id: &str) -> Agreement {
        look(&self.cx(), id).await.unwrap_or_else(|e| panic!("look: {} {:?}", e.error, e.detail))
    }
    pub(crate) fn state(&self, id: &str) -> String {
        self.db.with(|c| get(c, id)).unwrap().unwrap().state
    }
    pub(crate) fn bal(&self, who: &str) -> i64 {
        self.db.account(who).unwrap().map(|a| a.balance_minor).unwrap_or(0)
    }
    pub(crate) fn my_entry(&self, id: &str, entry: &str) -> Option<Value> {
        self.chain.entry(&record::writer_path(id, ME), entry)
    }
}

/// The money part every test agreement uses unless it says otherwise. Tests
/// name their agreements with a `tag`; it goes into the salt, so each tag is
/// a different proposal and therefore a different id. 50.00 + 0.50 + 5.00 +
/// 1% of 50.00 (0.50) = 56.00 in all.
pub(crate) fn money_part(tag: &str, latest_deadline_at: Option<i64>) -> Value {
    let mut m = json!({ "v": 1, "salt": format!("money-salt-{tag}"), "price": { "amount": "50.00", "currency": "USD" },
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
        "contribution": { "recipient": FUND, "percentage": 1.0 } });
    if let Some(t) = latest_deadline_at {
        m["latest_deadline_at"] = json!(t);
    }
    m
}

pub(crate) fn proposal(tag: &str) -> Value {
    proposal_for(&money_part(tag, None))
}

/// The id of the agreement `proposal(tag)` opens.
pub(crate) fn aid(tag: &str) -> String {
    record::agreement_id(&proposal(tag))
}

pub(crate) fn proposal_for(money: &Value) -> Value {
    json!({ "v": 1, "mode": "commitment",
        "commitment": chain::terms::combine(&chain::terms::hash(money), REST_HASH),
        "parties": { "proposer": ALICE, "acceptor": BOB },
        "roles": { "payer": ALICE, "payee": BOB },
        "adjudicator": JUDGE, "paymaster": ME,
        "contribution": money["contribution"].clone(), "fees": money["fees"].clone(),
        "expires_at": T0 + 3600 })
}

/// The commit request for the usual agreement named `tag`.
pub(crate) fn request(grant: &str, tag: &str) -> CommitRequest {
    request_for(grant, &aid(tag), money_part(tag, None))
}

pub(crate) fn request_for(grant: &str, id: &str, money: Value) -> CommitRequest {
    CommitRequest { presentation: grant.into(), agreement: id.into(), terms: OpenedTerms { money, rest_hash: Some(REST_HASH.into()) } }
}

/// The refusal code a commit gets.
async fn refused(cx: &Ctx<'_>, req: CommitRequest) -> &'static str {
    commit(cx, req).await.err().expect("refused").error
}

fn contrib(v: Value, price: i64) -> Result<i64, Refusal> {
    contribution_minor(&v, price)
}

#[test]
fn contribution_combines_operands_and_refuses_ambiguity() {
    // max(): the floor. 0.01% of $100 is 1 cent; on a $1 deal the absolute wins.
    assert_eq!(contrib(json!({"fn": "max", "amount": "0.01", "percentage": 0.01}), 10000).unwrap(), 1);
    assert_eq!(contrib(json!({"fn": "max", "amount": "0.01", "percentage": 0.01}), 100).unwrap(), 1);
    assert_eq!(contrib(json!({"fn": "max", "amount": "0.01", "percentage": 1.0}), 100000).unwrap(), 1000);
    // min(): a ceiling on both.
    assert_eq!(contrib(json!({"fn": "min", "amount": "0.01", "percentage": 1.0}), 100000).unwrap(), 1);
    // One operand needs no fn.
    assert_eq!(contrib(json!({"percentage": 1.0}), 10000).unwrap(), 100);
    assert_eq!(contrib(json!({"amount": "0.25"}), 10000).unwrap(), 25);
    assert_eq!(contrib(json!({}), 10000).unwrap(), 0);
    // Both operands with no fn: refused, not guessed.
    assert!(contrib(json!({"amount": "0.01", "percentage": 1.0}), 10000).is_err());
}

#[test]
fn a_malformed_contribution_refuses_instead_of_charging_zero() {
    assert!(contrib(json!({"percentage": "lots"}), 10000).is_err());
    assert!(contrib(json!({"percentage": -1.0}), 10000).is_err());
    assert!(contrib(json!({"amount": "free"}), 10000).is_err());
}

#[tokio::test]
async fn commit_then_acknowledgement_pays_everyone() {
    let s = setup();
    let id = s.agree("a1");
    let e = commit(&s.cx(), request(&s.grant(), "a1")).await.unwrap();
    assert_eq!(e.state, "committed");
    assert_eq!((e.payer.as_str(), e.payer_account.as_str()), (ALICE, ALICE_PERSON));
    assert_eq!((e.payee.as_str(), e.payee_account.as_str()), (BOB, BOB_PERSON));
    assert_eq!(e.manager, MANAGER);
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 5_600);
    // The record says so, with no amount and no accounts.
    assert_eq!(s.my_entry(&id, "committed"), Some(json!({ "v": 1, "id": id })));
    assert_eq!(public_view(&e), json!({ "id": id, "state": "committed", "outcome": null }));

    // Nothing on the record yet: silence releases nothing.
    assert_eq!(s.look(&id).await.state, "committed");
    // The payee cannot settle in its own favour by acknowledging.
    s.evidence(&id, "ev_bob", BOB, "acknowledgement");
    // The payer's acknowledgement counts only once the record has confirmed
    // it, when it is for this agreement, and when it says it is by the payer.
    s.chain.pending(&record::evidence_path(&id, ALICE), "ev_pending", ALICE, json!({ "v": 1, "id": id, "kind": "acknowledgement", "by": ALICE }));
    s.chain.put(&record::evidence_path(&id, ALICE), "ev_other", ALICE, json!({ "v": 1, "id": aid("another"), "kind": "acknowledgement", "by": ALICE }));
    s.chain.put(&record::evidence_path(&id, ALICE), "ev_notby", ALICE, json!({ "v": 1, "id": id, "kind": "acknowledgement", "by": BOB }));
    // Nor does one a stranger wrote under its own name.
    s.chain.put(&record::evidence_path(&id, "mallory@evil.test"), "ev_m", "mallory@evil.test", json!({ "v": 1, "id": id, "kind": "acknowledgement", "by": ALICE }));
    assert_eq!(s.look(&id).await.state, "committed");
    assert_eq!(s.bal(BOB_PERSON), 0);

    s.evidence(&id, "ev_ack", ALICE, "acknowledgement");
    let e = s.look(&id).await;
    assert_eq!(e.state, "settled");
    assert_eq!(e.outcome.as_deref(), Some("acknowledged"));
    assert_eq!(s.bal(BOB_PERSON), 5_000, "the price lands on bob's person");
    assert_eq!(s.bal(BOB), 0, "never on the agent");
    assert_eq!(s.bal("paymaster"), 50);
    assert_eq!(s.bal(FUND), 50);
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 5_600 + 500, "the unused adjudicator fee goes back to alice's person");
    assert_eq!(s.bal(JUDGE), 0);
    assert_eq!(s.my_entry(&id, "settled"), Some(json!({ "v": 1, "id": id, "outcome": "acknowledged" })));
    assert_eq!(*s.publisher.attested.lock().unwrap(), vec![(ALICE.to_string(), "acknowledged".to_string()), (BOB.to_string(), "acknowledged".to_string())]);
    assert_eq!(public_view(&e), json!({ "id": id, "state": "settled", "outcome": "acknowledged" }));

    // Looking again changes nothing and writes nothing.
    assert_eq!(s.look(&id).await.state, "settled");
    assert_eq!(s.bal(BOB_PERSON), 5_000);
    assert_eq!(s.chain.count(&record::writer_path(&id, ME), "settled"), 1);
    assert_eq!(s.publisher.attested.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_repeat_commit_returns_the_first_result_and_charges_nothing() {
    let s = setup();
    let id = s.committed("i1").await;
    let before = s.bal(ALICE_PERSON);
    let again = commit(&s.cx(), request(&s.grant(), "i1")).await.unwrap();
    assert_eq!((again.id.as_str(), again.state.as_str()), (id.as_str(), "committed"));
    assert_eq!(s.bal(ALICE_PERSON), before, "nothing charged the second time");
    assert_eq!(s.chain.count(&record::writer_path(&id, ME), "committed"), 1, "and nothing written twice");
    // The ceiling counts it once.
    assert_eq!(s.db.with(|c| Ok(ceiling_used(c, ALICE_PERSON, MANAGER, crate::grant::Period::Forever, db::now())?)).unwrap(), 5_600);
    // The repeat needs nothing from the record or from the opened terms.
    let bare = CommitRequest { presentation: s.grant(), agreement: id.clone(), terms: OpenedTerms::default() };
    assert_eq!(commit(&s.cx_reading(&NoClock(&s.chain)), bare).await.unwrap().state, "committed");
    // It still needs the grant, and the grant of the account that paid.
    assert_eq!(refused(&s.cx(), request("not~a~real~one", "i1")).await, "no_grant");
    let carol = presentation(&s.issuer, "carol@z.test", MANAGER, vec![commit_scope("1000.00", None)], 30);
    assert_eq!(refused(&s.cx(), request(&carol, "i1")).await, "not_your_agent");
    assert_eq!(s.bal(ALICE_PERSON), before);

    // A `committed` entry that never reached the record is written again on
    // a repeat, and on a look.
    s.chain.remove(&record::writer_path(&id, ME), "committed");
    commit(&s.cx(), request(&s.grant(), "i1")).await.unwrap();
    assert_eq!(s.chain.count(&record::writer_path(&id, ME), "committed"), 1);
    s.chain.remove(&record::writer_path(&id, ME), "committed");
    s.look(&id).await;
    assert_eq!(s.chain.count(&record::writer_path(&id, ME), "committed"), 1);
    // The same for `settled`.
    s.evidence(&id, "ev_ack", ALICE, "acknowledgement");
    s.look(&id).await;
    s.chain.remove(&record::writer_path(&id, ME), "settled");
    s.look(&id).await;
    assert_eq!(s.my_entry(&id, "settled"), Some(json!({ "v": 1, "id": id, "outcome": "acknowledged" })));
    // A repeat after settling still gets the first answer's agreement back.
    assert_eq!(commit(&s.cx(), request(&s.grant(), "i1")).await.unwrap().id, id);
    assert_eq!(s.bal(ALICE_PERSON), before + 500);
}

#[tokio::test]
async fn no_grant_without_a_verified_pay_commit_with_a_cap() {
    let s = setup();
    s.agree("g1");
    // Not a presentation at all.
    assert_eq!(refused(&s.cx(), request("not~a~real~one", "g1")).await, "no_grant");
    // A grant for setup only.
    let setup_only = s.grant_with(vec![ScopeEntry::Bare(SETUP_SCOPE.into())]);
    assert_eq!(refused(&s.cx(), request(&setup_only, "g1")).await, "no_grant");
    // pay:commit with no cap is not a ceiling anyone approved.
    let uncapped = s.grant_with(vec![ScopeEntry::Bare(COMMIT_SCOPE.into())]);
    assert_eq!(refused(&s.cx(), request(&uncapped, "g1")).await, "no_grant");
    // A cap on some other scope is not a ceiling for commits.
    let other = s.grant_with(vec![ScopeEntry::Parameterized(ScopeParams {
        scope: "pay:transfer".into(), mode: None, cap: Some(Cap { amount: "1000.00".into(), currency: "USD".into(), window: None }),
        counterparties: None, max_duration: None, min_reputation: None,
    })]);
    assert_eq!(refused(&s.cx(), request(&other, "g1")).await, "no_grant");
    // The right grant, made out to another paymaster.
    let elsewhere = presentation_to(&s.issuer, ALICE_PERSON, MANAGER, "https://other-pay.test", vec![commit_scope("1000.00", None)], 1, test_iat());
    assert_eq!(refused(&s.cx(), request(&elsewhere, "g1")).await, "no_grant");
    // An id that is not one is refused before anything else.
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), "agr_test", money_part("g1", None))).await, "bad_request");
    assert_eq!(s.bal(ALICE_PERSON), 100_000, "nothing was charged");
}

#[tokio::test]
async fn no_contract_unless_proposal_and_acceptance_are_confirmed_and_in_order() {
    let s = setup();
    let alice_path = |tag: &str| record::writer_path(&aid(tag), ALICE);
    let bob_path = |tag: &str| record::writer_path(&aid(tag), BOB);
    let acceptance = |tag: &str| json!({ "v": 1, "id": aid(tag) });
    let try_commit = |tag: &'static str| {
        let s = &s;
        async move { refused(&s.cx(), request(&s.grant(), tag)).await }
    };

    // Nothing on the record.
    assert_eq!(try_commit("c1").await, "no_contract");
    // A proposal nobody accepted.
    s.chain.put_for(&alice_path("c1"), "proposal", ALICE, ALICE_PERSON, proposal("c1"));
    assert_eq!(try_commit("c1").await, "no_contract");
    // An acceptance the record has not confirmed.
    s.chain.pending(&bob_path("c1"), "acceptance", BOB, acceptance("c1"));
    assert_eq!(try_commit("c1").await, "no_contract");

    // An acceptance counts only under the acceptor's own name: somebody
    // else's under theirs is not one, and neither is one at the acceptor's
    // place that the record attributes to somebody else.
    s.chain.put_for(&alice_path("c2"), "proposal", ALICE, ALICE_PERSON, proposal("c2"));
    s.chain.put(&record::writer_path(&aid("c2"), "carol+agent@z.test"), "acceptance", "carol+agent@z.test", acceptance("c2"));
    assert_eq!(try_commit("c2").await, "no_contract");
    s.chain.put(&bob_path("c2"), "acceptance", "carol+agent@z.test", acceptance("c2"));
    assert_eq!(try_commit("c2").await, "no_contract");

    // An acceptance that cites another agreement.
    s.chain.put_for(&alice_path("c3"), "proposal", ALICE, ALICE_PERSON, proposal("c3"));
    s.chain.put_for(&bob_path("c3"), "acceptance", BOB, BOB_PERSON, acceptance("c2"));
    assert_eq!(try_commit("c3").await, "no_contract");

    // A proposal not written by the proposer it names is not the proposal.
    s.chain.put(&alice_path("c4"), "proposal", "mallory@evil.test", proposal("c4"));
    s.chain.put_for(&bob_path("c4"), "acceptance", BOB, BOB_PERSON, acceptance("c4"));
    assert_eq!(try_commit("c4").await, "no_contract");

    // An acceptance that is on the record before the proposal.
    s.chain.put_for(&bob_path("c5"), "acceptance", BOB, BOB_PERSON, acceptance("c5"));
    s.chain.put_for(&alice_path("c5"), "proposal", ALICE, ALICE_PERSON, proposal("c5"));
    assert_eq!(try_commit("c5").await, "no_contract");

    // A proposal the record has not confirmed.
    s.chain.pending(&alice_path("c6"), "proposal", ALICE, proposal("c6"));
    s.chain.put_for(&bob_path("c6"), "acceptance", BOB, BOB_PERSON, acceptance("c6"));
    assert_eq!(try_commit("c6").await, "no_contract");

    // A proposal with no expiry, or whose roles are not its two parties.
    let mut open_ended = proposal("c7");
    open_ended.as_object_mut().unwrap().remove("expires_at");
    let id = s.agree_on(open_ended);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("c7", None))).await, "no_contract");
    let mut third_party = proposal("c8");
    third_party["roles"]["payee"] = json!("carol+agent@z.test");
    let id = s.agree_on(third_party);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("c8", None))).await, "no_contract");

    // Accepted exactly when the proposal expires is in time; a second later
    // is not. The time is the record's, on the acceptance entry.
    s.chain.put_for(&alice_path("c9"), "proposal", ALICE, ALICE_PERSON, proposal("c9"));
    s.chain.put_for(&alice_path("c10"), "proposal", ALICE, ALICE_PERSON, proposal("c10"));
    s.chain.advance(3600);
    s.chain.put_for(&bob_path("c9"), "acceptance", BOB, BOB_PERSON, acceptance("c9"));
    s.chain.advance(1);
    s.chain.put_for(&bob_path("c10"), "acceptance", BOB, BOB_PERSON, acceptance("c10"));
    assert_eq!(try_commit("c10").await, "no_contract");
    assert_eq!(commit(&s.cx(), request(&s.grant(), "c9")).await.unwrap().state, "committed");

    // A stranger who got there first with junk blocks nobody: the real pair
    // is still found beside it.
    // (The record has moved on past the usual expiry, so this one expires later.)
    let mut later = proposal("c11");
    later["expires_at"] = json!(T0 + 86_400);
    let id = record::agreement_id(&later);
    s.chain.put(&record::writer_path(&id, "mallory@evil.test"), "proposal", "mallory@evil.test", json!({ "junk": true }));
    s.chain.put(&record::writer_path(&id, "mallory@evil.test"), "acceptance", "mallory@evil.test", json!({ "junk": true }));
    s.agree_on(later);
    assert_eq!(commit(&s.cx(), request_for(&s.grant(), &id, money_part("c11", None))).await.unwrap().id, id);
}

#[tokio::test]
async fn wrong_paymaster_when_the_proposal_names_another() {
    let s = setup();
    let mut p = proposal("w1");
    p["paymaster"] = json!("other-paymaster@dsp.test");
    let id = s.agree_on(p);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("w1", None))).await, "wrong_paymaster");
    // The origin is not the identity.
    let mut p = proposal("w2");
    p["paymaster"] = json!(ORIGIN);
    let id = s.agree_on(p);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("w2", None))).await, "wrong_paymaster");
}

#[tokio::test]
async fn not_your_agent_unless_the_payers_entry_was_written_for_the_account() {
    let s = setup();
    // The paying agent's proposal was written under somebody else's grant.
    let id = aid("n1");
    s.chain.put_for(&record::writer_path(&id, ALICE), "proposal", ALICE, "mallory@evil.test", proposal("n1"));
    s.chain.put_for(&record::writer_path(&id, BOB), "acceptance", BOB, BOB_PERSON, json!({ "v": 1, "id": id }));
    assert_eq!(refused(&s.cx(), request(&s.grant(), "n1")).await, "not_your_agent");
    // Written in the agent's own name: the person behind it is the agent,
    // which is not the account either.
    let id = aid("n2");
    s.chain.put(&record::writer_path(&id, ALICE), "proposal", ALICE, proposal("n2"));
    s.chain.put_for(&record::writer_path(&id, BOB), "acceptance", BOB, BOB_PERSON, json!({ "v": 1, "id": id }));
    assert_eq!(refused(&s.cx(), request(&s.grant(), "n2")).await, "not_your_agent");
    // The payee's person cannot commit the payer's side.
    s.agree("n3");
    let bobs = presentation(&s.issuer, BOB_PERSON, MANAGER, vec![commit_scope("1000.00", None)], 31);
    assert_eq!(refused(&s.cx(), request(&bobs, "n3")).await, "not_your_agent");
    assert_eq!(s.bal(ALICE_PERSON), 100_000);
}

/// Managed agents. An agent that writes on a chain is still the author of its
/// entries, with its owner as their grantor, so the commit its manager asks
/// for (on the owner's own four-object `pay:` grant) is checked exactly as
/// before. The agent's chain itself reaches no money of the owner's.
#[tokio::test]
async fn a_managed_agents_chain_never_reaches_its_owners_money() {
    let s = setup();
    // What the record shows after a chained write: creator = the agent,
    // grantor = the owner. The manager commits on the owner's grant.
    let id = s.agree("m1");
    let e = commit(&s.cx(), request(&s.grant(), "m1")).await.unwrap();
    assert_eq!((e.id.as_str(), e.payer_account.as_str()), (id.as_str(), ALICE_PERSON));
    let held = s.bal(ALICE_PERSON);
    assert_eq!(held, 100_000 - 5_600);
    // The manager is neither party nor account: an entry whose grantor is
    // the manager is not the owner's agent's.
    let id2 = aid("m2");
    s.chain.put_for(&record::writer_path(&id2, ALICE), "proposal", ALICE, MANAGER, proposal("m2"));
    s.chain.put_for(&record::writer_path(&id2, BOB), "acceptance", BOB, BOB_PERSON, json!({ "v": 1, "id": id2 }));
    assert_eq!(refused(&s.cx(), request(&s.grant(), "m2")).await, "not_your_agent");

    // The agent's own chain, were a `pay:` scope ever passed down it, is
    // refused everywhere a grant reaches the owner's account.
    s.agree("m3");
    let chain = |scopes, idx| chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, scopes, idx);
    let with_commit = chain(vec![commit_scope("1000.00", Some("P30D"))], 60);
    assert_eq!(refused(&s.cx(), request(&with_commit, "m3")).await, "no_grant");
    let with_setup = chain(vec![ScopeEntry::Bare(SETUP_SCOPE.into())], 61);
    assert_eq!(crate::accounts::status(&s.verify, &s.db, s.chain.as_ref(), "USD", &with_setup).await.err().unwrap().error, "verification_failed");
    assert_eq!(crate::accounts::status(&s.verify, &s.db, s.chain.as_ref(), "USD", &with_commit).await.err().unwrap().error, "verification_failed");
    let mut transfer = capped("20.00", "USD", None);
    if let ScopeEntry::Parameterized(p) = &mut transfer {
        p.scope = "pay:transfer".into();
    }
    let with_transfer = chain(vec![transfer], 62);
    let paid = crate::pay::pay(&s.verify, &s.db, "USD", crate::pay::PayRequest { presentation: with_transfer, amount: "1.00".into(), currency: "USD".into(), payee: BOB_PERSON.into(), memo: None }).await;
    assert_eq!(paid.err().unwrap().error, "no_grant");
    assert_eq!(s.bal(ALICE_PERSON), held, "nothing moved");
    assert_eq!(s.state(&id), "committed");
}

/// A managed agent that signs in to the paymaster (its record carries
/// `login`, no `pay:` scope) is itself, on its own account, exactly as an
/// agent on a four-object delegated grant is. Neither is its owner.
#[tokio::test]
async fn a_managed_agent_signed_in_is_its_own_account() {
    let s = setup();
    let login = || vec![ScopeEntry::Bare("login".into())];
    let chained = crate::grant::caller(&s.verify, &chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, login(), 70)).await.unwrap();
    let direct = crate::grant::caller(&s.verify, &presentation(&s.issuer, ALICE_PERSON, ALICE, login(), 71)).await.unwrap();
    for c in [&chained, &direct] {
        assert_eq!((c.account.as_str(), c.actor.as_str(), c.is_itself()), (ALICE, ALICE, true));
    }
    // Its status is its own account's (empty), not the owner's.
    let v = crate::accounts::status(&s.verify, &s.db, s.chain.as_ref(), "USD", &chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, login(), 72)).await.unwrap();
    assert_eq!(v["balance"], "0.00");
    // With neither `login` nor a `pay:` scope it is nobody's account, as before.
    let other = crate::grant::caller(&s.verify, &chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, vec![ScopeEntry::Bare("other".into())], 73)).await.unwrap();
    assert!(!other.is_itself() && other.account == ALICE);
    assert_eq!(crate::accounts::status(&s.verify, &s.db, s.chain.as_ref(), "USD", &chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, vec![ScopeEntry::Bare("other".into())], 74)).await.err().unwrap().error, "no_grant");
}

/// When the acceptor is the one paying, its acceptance is the entry that
/// says whose agent it is, and the proposer's person is who gets paid.
#[tokio::test]
async fn the_paying_role_decides_which_entry_names_the_account() {
    let s = setup();
    s.db.with(|c| {
        Db::adjust(c, BOB_PERSON, "USD", 10_000, "credit", None)?;
        set_flags(c, BOB_PERSON, "USD", Some(true), None)?;
        set_flags(c, ALICE_PERSON, "USD", None, Some(true))?;
        Ok(())
    })
    .unwrap();
    let mut p = proposal("role");
    p["roles"] = json!({ "payer": BOB, "payee": ALICE });
    let id = s.agree_on(p);
    // Alice's grant does not pay for Bob's side.
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("role", None))).await, "not_your_agent");
    let bobs = presentation(&s.issuer, BOB_PERSON, MANAGER, vec![commit_scope("1000.00", None)], 32);
    let e = commit(&s.cx(), request_for(&bobs, &id, money_part("role", None))).await.unwrap();
    assert_eq!((e.payer_account.as_str(), e.payee_account.as_str()), (BOB_PERSON, ALICE_PERSON));
    assert_eq!(s.bal(BOB_PERSON), 10_000 - 5_600);
}

#[tokio::test]
async fn everyone_who_may_be_paid_must_be_set_up_to_be() {
    let s = setup();
    let off = |who: &str| s.db.with(|c| Ok(set_flags(c, who, "USD", None, Some(false))?)).unwrap();
    let on = |who: &str| s.db.with(|c| Ok(set_flags(c, who, "USD", None, Some(true))?)).unwrap();
    s.agree("p1");
    off(BOB_PERSON);
    assert_eq!(refused(&s.cx(), request(&s.grant(), "p1")).await, "payee_not_set_up");
    on(BOB_PERSON);
    // It is the payee's PERSON that is paid: an account for the agent's own
    // identity is not the one.
    off(JUDGE);
    assert_eq!(refused(&s.cx(), request(&s.grant(), "p1")).await, "adjudicator_not_set_up");
    on(JUDGE);
    off(FUND);
    assert_eq!(refused(&s.cx(), request(&s.grant(), "p1")).await, "recipient_not_set_up");
    // An adjudicator nobody has heard of here has no account at all.
    let mut p = proposal("p2");
    p["adjudicator"] = json!("stranger@dsp.test");
    let id = s.agree_on(p);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money_part("p2", None))).await, "adjudicator_not_set_up");
    // A contribution of nothing needs no recipient to be set up.
    let mut money = money_part("p3", None);
    money["contribution"] = json!({ "recipient": FUND, "percentage": 0.0 });
    let id = s.agree_on(proposal_for(&money));
    let e = commit(&s.cx(), request_for(&s.grant(), &id, money)).await.unwrap();
    assert_eq!(e.contribution_minor, 0);
    // A contribution that names nobody is refused rather than kept.
    let mut money = money_part("p4", None);
    money["contribution"] = json!({ "percentage": 1.0 });
    let id = s.agree_on(proposal_for(&money));
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, money)).await, "recipient_not_set_up");
    on(FUND);
    assert_eq!(commit(&s.cx(), request(&s.grant(), "p1")).await.unwrap().state, "committed");
}

/// The recipient the record names in `/sys/contribution` is set up on first
/// use: a fund has nobody to sign in for it (fund@dsp.fyi, first deal,
/// 2026-12-14). Anyone else still has to set up an account.
#[tokio::test]
async fn the_records_own_contribution_recipient_is_set_up_on_first_use() {
    let s = setup();
    s.db.with(|c| Ok(set_flags(c, FUND, "USD", None, Some(false))?)).unwrap();
    let id = s.agree("f1");
    // Not named by the record (nothing there yet, then pending, then someone else): refused.
    assert_eq!(refused(&s.cx(), request(&s.grant(), "f1")).await, "recipient_not_set_up");
    s.chain.pending("/sys/", "contribution", "sys", json!({ "recipient": FUND }));
    assert_eq!(refused(&s.cx(), request(&s.grant(), "f1")).await, "recipient_not_set_up");
    s.chain.remove("/sys/", "contribution");
    s.chain.put("/sys/", "contribution", "sys", json!({ "recipient": "someone-else@dsp.test" }));
    assert_eq!(refused(&s.cx(), request(&s.grant(), "f1")).await, "recipient_not_set_up");
    // Named by the record: set up, and the commit goes through.
    s.chain.remove("/sys/", "contribution");
    s.chain.put("/sys/", "contribution", "sys", json!({ "recipient": FUND, "suggested_percentage": 0.5 }));
    let e = commit(&s.cx(), request(&s.grant(), "f1")).await.unwrap();
    assert_eq!(e.state, "committed");
    assert_eq!(e.contribution_recipient.as_deref(), Some(FUND));
    assert!(s.db.with(|c| Ok(crate::accounts::flags(c, FUND)?)).unwrap().can_be_paid);
    let _ = id;
}

/// The amounts come from what both parties signed, not from the caller.
#[tokio::test]
async fn the_money_part_must_be_the_one_committed_to() {
    let s = setup();
    // A cheaper price than the proposal committed to.
    let id = s.agree("m1");
    let mut cheap = money_part("m1", None);
    cheap["price"]["amount"] = json!("5.00");
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, cheap)).await, "terms_mismatch");
    // The right money part against another rest.
    let mut other = request(&s.grant(), "m1");
    other.terms.rest_hash = Some("sha256:other".into());
    assert_eq!(refused(&s.cx(), other).await, "terms_mismatch");
    // Fees in the clear that differ from the committed ones.
    let mut p = proposal("m3");
    p["fees"] = json!({ "paymaster": "0.00", "adjudicator": "5.00" });
    let id3 = s.agree_on(p);
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id3, money_part("m3", None))).await, "terms_mismatch");
    // Nothing opened at all.
    let none = CommitRequest { presentation: s.grant(), agreement: id.clone(), terms: OpenedTerms::default() };
    assert_eq!(refused(&s.cx(), none).await, "bad_request");
    assert_eq!(s.bal(ALICE_PERSON), 100_000);
    // And the matching one commits.
    assert_eq!(commit(&s.cx(), request(&s.grant(), "m1")).await.unwrap().price_minor, 5_000);
}

#[tokio::test]
async fn the_terms_must_pay_the_listed_fee_in_a_currency_handled_here() {
    let s = setup();
    // Both parties agreed a paymaster fee below the listed one.
    let mut low = money_part("f1", None);
    low["fees"]["paymaster"] = json!("0.49");
    let id = s.agree_on(proposal_for(&low));
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, low)).await, "fee_too_low");
    // No paymaster fee at all.
    let mut none = money_part("f2", None);
    none["fees"] = json!({ "adjudicator": "5.00" });
    let id = s.agree_on(proposal_for(&none));
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, none)).await, "fee_too_low");
    // More than the listed fee is fine.
    let mut more = money_part("f3", None);
    more["fees"]["paymaster"] = json!("0.75");
    let id = s.agree_on(proposal_for(&more));
    assert_eq!(commit(&s.cx(), request_for(&s.grant(), &id, more)).await.unwrap().paymaster_fee_minor, 75);

    // A price in a currency this paymaster does not handle.
    let mut eur = money_part("f4", None);
    eur["price"]["currency"] = json!("EUR");
    let id = s.agree_on(proposal_for(&eur));
    assert_eq!(refused(&s.cx(), request_for(&s.grant(), &id, eur)).await, "unsupported_currency");
    // A ceiling in one.
    s.agree("f5");
    let eur_grant = s.grant_with(vec![capped("1000.00", "EUR", None)]);
    assert_eq!(refused(&s.cx(), request(&eur_grant, "f5")).await, "unsupported_currency");
}

/// A public proposal carries its terms; the caller's figures are ignored.
#[tokio::test]
async fn a_public_proposal_is_committed_at_the_price_on_the_record() {
    let s = setup();
    let mut p = proposal("pub");
    p["mode"] = json!("public");
    p.as_object_mut().unwrap().remove("commitment");
    p["terms"] = json!({ "v": 1, "salt": "s", "money_salt": "m", "title": "t",
        "price": { "amount": "40.00", "currency": "USD" },
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
        "contribution": { "recipient": FUND, "percentage": 1.0 } });
    let id = s.agree_on(p);
    let mut theirs = money_part("pub", None);
    theirs["price"]["amount"] = json!("1.00");
    assert_eq!(commit(&s.cx(), request_for(&s.grant(), &id, theirs)).await.unwrap().price_minor, 4_000);
    // And with nothing opened at all.
    let mut p2 = proposal("pub2");
    p2.as_object_mut().unwrap().remove("commitment");
    p2["terms"] = json!({ "v": 1, "salt": "s2", "money_salt": "m2", "price": { "amount": "40.00", "currency": "USD" },
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" }, "contribution": { "recipient": FUND, "percentage": 1.0 } });
    let id = s.agree_on(p2);
    let bare = CommitRequest { presentation: s.grant(), agreement: id, terms: OpenedTerms::default() };
    assert_eq!(commit(&s.cx(), bare).await.unwrap().price_minor, 4_000);
}

#[tokio::test]
async fn payment_failed_when_the_account_cannot_or_does_not_pay() {
    let s = setup();
    s.agree("y1");
    // The person never chose to pay from this account.
    s.db.with(|c| Ok(set_flags(c, ALICE_PERSON, "USD", Some(false), None)?)).unwrap();
    assert_eq!(refused(&s.cx(), request(&s.grant(), "y1")).await, "payment_failed");
    s.db.with(|c| Ok(set_flags(c, ALICE_PERSON, "USD", Some(true), None)?)).unwrap();
    // The balance does not cover it.
    s.db.with(|c| Db::adjust(c, ALICE_PERSON, "USD", -(100_000 - 5_599), "debit", None)).unwrap();
    assert_eq!(refused(&s.cx(), request(&s.grant(), "y1")).await, "payment_failed");
    assert_eq!(s.bal(ALICE_PERSON), 5_599);
    assert!(s.db.with(|c| get(c, &aid("y1"))).unwrap().is_none(), "nothing was committed");
    assert!(s.my_entry(&aid("y1"), "committed").is_none(), "and nothing written");
    // A refused charge uses none of the ceiling.
    assert_eq!(s.db.with(|c| Ok(ceiling_used(c, ALICE_PERSON, MANAGER, crate::grant::Period::Forever, db::now())?)).unwrap(), 0);
    // One cent more and it goes through.
    s.db.with(|c| Db::adjust(c, ALICE_PERSON, "USD", 1, "credit", None)).unwrap();
    assert_eq!(commit(&s.cx(), request(&s.grant(), "y1")).await.unwrap().state, "committed");
    assert_eq!(s.bal(ALICE_PERSON), 0);
}

/// The ceiling is one budget for an (account, manager) pair: across
/// agreements, across a re-issued grant, and whatever happens to the money
/// afterwards. Its windows tile from the pair's first commit.
#[tokio::test]
async fn the_ceiling_holds_across_agreements_and_reissued_grants() {
    let s = setup();
    for tag in ["s1", "s2", "s3", "s4", "s5", "s6"] {
        s.agree(tag);
    }
    let month = 30 * 86_400;
    let t = 1_000_000;
    // Each agreement costs 56.00, so 150.00 a month admits exactly two.
    let issued = |idx: u64, iat: i64, cap: &str| presentation_to(&s.issuer, ALICE_PERSON, MANAGER, ORIGIN, vec![commit_scope(cap, Some("P30D"))], idx, iat);
    let grant = issued(1, test_iat() - 5_000, "150.00");
    let cx = s.cx();
    commit_at(&s, &cx, request(&grant, "s1"), t).await.unwrap();
    commit_at(&s, &cx, request(&grant, "s2"), t + 1000).await.unwrap();
    let e = commit_at(&s, &cx, request(&grant, "s3"), t + 2000).await.err().unwrap();
    assert_eq!(e.error, "over_ceiling");
    let d = e.detail.unwrap_or_default();
    assert!(d.contains("38.00") && d.contains("112.00"), "should say what is left and what is committed: {d}");
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 2 * 5_600);

    // The same grant approved again is a new warrant, issued later. It does
    // not start a new budget.
    let reissued = issued(2, test_iat() - 1_000, "150.00");
    assert_eq!(commit_at(&s, &cx, request(&reissued, "s3"), t + 3000).await.err().unwrap().error, "over_ceiling");

    // A refund does not give the amount back: s1 is ruled wholly for the
    // payer, and the ceiling is as full as before.
    let id1 = aid("s1");
    s.evidence(&id1, "ev_d", ALICE, "dispute");
    s.ruling(&id1, JUDGE, json!({ "outcome": "payer", "fee": "escrow" }));
    assert_eq!(s.look(&id1).await.outcome.as_deref(), Some("ruled:payer"));
    assert_eq!(commit_at(&s, &cx, request(&grant, "s3"), t + 4000).await.err().unwrap().error, "over_ceiling");

    // What the manager is told about the ceiling says the same.
    assert_eq!(s.db.with(|c| Ok(ceiling_used(c, ALICE_PERSON, MANAGER, crate::grant::Period::Secs(month), t + 4000)?)).unwrap(), 11_200);

    // Another manager holding its own grant from Alice has its own budget.
    let other = presentation(&s.issuer, ALICE_PERSON, "other-manager@m.test", vec![commit_scope("150.00", Some("P30D"))], 3);
    assert_eq!(commit_at(&s, &cx, request(&other, "s4"), t + 5000).await.unwrap().manager, "other-manager@m.test");

    // The window runs from the pair's FIRST commit, not from the grant and
    // not from the latest commit: one second short of 30 days after s1 it
    // is still full, and at 30 days a new one starts.
    assert_eq!(commit_at(&s, &cx, request(&reissued, "s3"), t + month - 1).await.err().unwrap().error, "over_ceiling");
    commit_at(&s, &cx, request(&reissued, "s3"), t + month).await.unwrap();
    assert_eq!(s.db.with(|c| Ok(ceiling_used(c, ALICE_PERSON, MANAGER, crate::grant::Period::Secs(month), T0 + t + month)?)).unwrap(), 5_600);
    // A larger ceiling on a re-issued grant applies at once, to the same count.
    let larger = issued(4, test_iat() - 500, "170.00");
    commit_at(&s, &cx, request(&larger, "s5"), t + month + 10).await.unwrap();
    commit_at(&s, &cx, request(&larger, "s6"), t + month + 20).await.unwrap();
    assert_eq!(s.db.with(|c| Ok(ceiling_used(c, ALICE_PERSON, MANAGER, crate::grant::Period::Secs(month), T0 + t + month + 30)?)).unwrap(), 3 * 5_600);
}

#[tokio::test]
async fn a_ceiling_with_no_window_is_for_ever() {
    let s = setup();
    for tag in ["l1", "l2"] {
        s.agree(tag);
    }
    let grant = s.grant_with(vec![commit_scope("60.00", None)]);
    let cx = s.cx();
    commit_at(&s, &cx, request(&grant, "l1"), 1_000).await.unwrap();
    assert_eq!(commit_at(&s, &cx, request(&grant, "l2"), 1_000 + 400 * 86_400).await.err().unwrap().error, "over_ceiling");
    // Exactly the ceiling fits.
    let exact = s.grant_with(vec![commit_scope("112.00", None)]);
    commit_at(&s, &cx, request(&exact, "l2"), 2_000).await.unwrap();
}

/// A ceiling "a month" is a calendar month from the first commit: it counts
/// again on the same day of the next month, however long the month is.
#[tokio::test]
async fn a_monthly_ceiling_counts_again_on_the_same_day_next_month() {
    let s = setup();
    for tag in ["m1", "m2", "m3"] {
        s.agree(tag);
    }
    // 56.00 each; 60.00 a month admits one.
    let grant = s.grant_with(vec![commit_scope("60.00", Some("P1M"))]);
    let cx = s.cx();
    let day = 86_400;
    // T0 is 15 January 2027, 08:00 UTC; January has 31 days.
    assert_eq!(chrono::DateTime::from_timestamp(T0, 0).unwrap().to_rfc3339(), "2027-01-15T08:00:00+00:00");
    commit_at(&s, &cx, request(&grant, "m1"), 0).await.unwrap();
    // 30 days on (14 February) is still the first month.
    assert_eq!(commit_at(&s, &cx, request(&grant, "m2"), 30 * day).await.err().unwrap().error, "over_ceiling");
    // 15 February, the same time of day: a new month.
    commit_at(&s, &cx, request(&grant, "m2"), 31 * day).await.unwrap();
    let (used, next) = s.db.with(|c| Ok(ceiling_window(c, ALICE_PERSON, MANAGER, crate::grant::Period::Months(1), T0 + 31 * day)?)).unwrap();
    assert_eq!(used, 5_600);
    assert_eq!(chrono::DateTime::from_timestamp(next.unwrap(), 0).unwrap().to_rfc3339(), "2027-03-15T08:00:00+00:00");
    // February has 28 days: 28 days later is 15 March, a third month.
    assert_eq!(commit_at(&s, &cx, request(&grant, "m3"), 58 * day).await.err().unwrap().error, "over_ceiling");
    commit_at(&s, &cx, request(&grant, "m3"), 59 * day).await.unwrap();
}

/// An id the paymaster has committed nothing to is refused without a read.
#[tokio::test]
async fn look_on_an_unknown_id_reads_nothing() {
    let s = setup();
    // On the record, accepted, but never committed here.
    let id = s.agree("u1");
    for unknown in [id.as_str(), "agr_test", ""] {
        assert_eq!(look(&s.cx_reading(&Untouchable), unknown).await.err().unwrap().error, "not_found");
    }
}

#[tokio::test]
async fn a_dispute_holds_the_money_and_an_acknowledgement_after_it_still_settles() {
    let s = setup();
    let id = s.committed("d1").await;
    // A dispute counts from either party, once confirmed; a stranger's does not.
    s.chain.put(&record::evidence_path(&id, "mallory@evil.test"), "ev_m", "mallory@evil.test", json!({ "v": 1, "id": id, "kind": "dispute", "by": "mallory@evil.test" }));
    s.chain.pending(&record::evidence_path(&id, BOB), "ev_p", BOB, json!({ "v": 1, "id": id, "kind": "dispute", "by": BOB }));
    assert_eq!(s.look(&id).await.state, "committed");
    s.chain.advance(120);
    s.evidence(&id, "ev_d", BOB, "dispute");
    s.chain.advance(500);
    let e = s.look(&id).await;
    assert_eq!(e.state, "disputed");
    assert_eq!(e.disputed_time, Some(T0 + 120), "the dispute's time is the entry's time on the record, not when anyone looked");
    assert_eq!(s.bal(BOB_PERSON), 0, "nothing has moved");
    assert_eq!(public_view(&e), json!({ "id": id, "state": "disputed", "outcome": null }));
    // A second dispute, by the other party, changes nothing.
    s.evidence(&id, "ev_d2", ALICE, "dispute");
    assert_eq!(s.look(&id).await.disputed_time, Some(T0 + 120));

    // The payer gives way: settled as acknowledged, with no adjudicator fee.
    s.evidence(&id, "ev_ack", ALICE, "acknowledgement");
    let e = s.look(&id).await;
    assert_eq!((e.state.as_str(), e.outcome.as_deref()), ("settled", Some("acknowledged")));
    assert_eq!(s.bal(BOB_PERSON), 5_000);
    assert_eq!(s.bal(JUDGE), 0);
}

#[tokio::test]
async fn a_ruling_settles_only_after_a_dispute_and_only_from_the_named_adjudicators_path() {
    let s = setup();
    let split = || json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "fee": "escrow", "reasoning": "partial delivery",
        "considered": { "through": T0, "opened": [] } });

    // A ruling with no dispute moves nothing, and a dispute written after it
    // does not make it count: the ruling has to come later in the record's
    // order than a party's dispute.
    let early = s.committed("r0").await;
    s.ruling(&early, JUDGE, split());
    assert_eq!(s.look(&early).await.state, "committed");
    s.evidence(&early, "ev_d", BOB, "dispute");
    assert_eq!(s.look(&early).await.state, "disputed");
    assert_eq!(s.bal(BOB_PERSON), 0);

    let id = s.committed("r1").await;
    s.evidence(&id, "ev_d", BOB, "dispute");
    assert_eq!(s.look(&id).await.state, "disputed");
    // A stranger's ruling under its own name; the adjudicator's person's;
    // one at the adjudicator's place that the record attributes to someone
    // else; one for another agreement; one not confirmed yet.
    s.ruling(&id, "someone@z.test", split());
    s.ruling(&id, "dan@dsp.test", split());
    assert_eq!(s.look(&id).await.state, "disputed");
    s.chain.put(&record::writer_path(&id, JUDGE), "ruling", "someone@z.test", json!({ "v": 1, "id": id, "outcome": "payee" }));
    assert_eq!(s.look(&id).await.state, "disputed");
    s.chain.put(&record::writer_path(&id, JUDGE), "ruling", JUDGE, json!({ "v": 1, "id": aid("r0"), "outcome": "payee" }));
    assert_eq!(s.look(&id).await.state, "disputed");
    s.chain.pending(&record::writer_path(&id, JUDGE), "ruling", JUDGE, json!({ "v": 1, "id": id, "outcome": "payee" }));
    assert_eq!(s.look(&id).await.state, "disputed");
    // A ruling that cannot be carried out moves nothing either.
    s.ruling(&id, JUDGE, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "30.00" } }));
    assert_eq!(s.look(&id).await.state, "disputed");
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE)), (0, 0));

    // The named adjudicator's ruling, at its own place.
    s.ruling(&id, JUDGE, split());
    let before = s.bal(ALICE_PERSON);
    let e = s.look(&id).await;
    assert_eq!(e.state, "settled");
    assert_eq!(e.outcome.as_deref(), Some("ruled:split"));
    assert_eq!(s.bal(BOB_PERSON), 3_000, "payee's share to bob's person");
    assert_eq!(s.bal(JUDGE), 500, "the adjudicator is paid as named");
    assert_eq!(s.bal(ALICE_PERSON) - before, 2_000, "payer's share to alice's person");
    assert_eq!(s.my_entry(&id, "settled"), Some(json!({ "v": 1, "id": id, "outcome": "ruled" })));
    assert_eq!(public_view(&e), json!({ "id": id, "state": "settled", "outcome": "ruled" }));
    assert_eq!(*s.publisher.attested.lock().unwrap(), vec![(ALICE.to_string(), "ruled:split".to_string()), (BOB.to_string(), "ruled:split".to_string())]);
    // Honoured once.
    s.look(&id).await;
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE)), (3_000, 500));
    // An acknowledgement after the ruling changes nothing.
    s.evidence(&id, "ev_late", ALICE, "acknowledgement");
    assert_eq!(s.look(&id).await.outcome.as_deref(), Some("ruled:split"));
    assert_eq!(s.bal(BOB_PERSON), 3_000);
}

/// Whichever of the payer's acknowledgement and the ruling is first in the
/// record's order decides.
#[tokio::test]
async fn an_acknowledgement_before_the_ruling_wins_even_if_nobody_looked_in_between() {
    let s = setup();
    let id = s.committed("o1").await;
    s.evidence(&id, "ev_d", BOB, "dispute");
    s.evidence(&id, "ev_ack", ALICE, "acknowledgement");
    s.ruling(&id, JUDGE, json!({ "outcome": "payer" }));
    assert_eq!(s.look(&id).await.outcome.as_deref(), Some("acknowledged"));
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE)), (5_000, 0));

    let id = s.committed("o2").await;
    s.evidence(&id, "ev_d", BOB, "dispute");
    s.ruling(&id, JUDGE, json!({ "outcome": "payer" }));
    s.evidence(&id, "ev_ack", ALICE, "acknowledgement");
    assert_eq!(s.look(&id).await.outcome.as_deref(), Some("ruled:payer"));
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE)), (5_000, 500));
}

#[tokio::test]
async fn every_outcome_settles_with_every_fee_allocation() {
    // Regression: shifting the fee onto a party whose share is zero (outcome
    // "payer" with fee "payee") refunded the fee to the other side without
    // taking it from anyone, the settlement did not balance, and the dispute
    // could not be settled. And fee "payer" moved the fee from the payer's
    // share to the payee, so the payer (who already funded the fee at the
    // commit) paid it twice; it now settles exactly like "escrow".
    // Price 50.00, adjudicator fee 5.00; alice holds 944.00 after the commit.
    let cases: [(&str, Option<(&str, &str)>, &str, i64, i64); 9] = [
        ("payee", None, "escrow", 5_000, 94_400),
        ("payee", None, "payee", 4_500, 94_900),
        ("payee", None, "payer", 5_000, 94_400),
        ("payer", None, "escrow", 0, 99_400),
        ("payer", None, "payee", 0, 99_400),
        ("payer", None, "payer", 0, 99_400),
        ("split", Some(("30.00", "20.00")), "escrow", 3_000, 96_400),
        ("split", Some(("30.00", "20.00")), "payee", 2_500, 96_900),
        ("split", Some(("30.00", "20.00")), "payer", 3_000, 96_400),
    ];
    // A sealed ruling pays exactly as the same ruling written in the clear
    // before 2026-12-12 did.
    for ((outcome, split, fee, bob, alice), sealed) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let s = setup();
        let id = s.committed("fee").await;
        s.evidence(&id, "ev_d", BOB, "dispute");
        let mut r = json!({ "outcome": outcome, "fee": fee, "reasoning": "x" });
        if let Some((a, b)) = split {
            r["split"] = json!({ "payee": a, "payer": b });
        }
        if sealed { s.sealed_ruling(&id, JUDGE, r) } else { s.ruling(&id, JUDGE, r) }
        let e = s.look(&id).await;
        assert_eq!(e.state, "settled", "{outcome}/{fee}");
        assert_eq!(s.bal(JUDGE), 500, "{outcome}/{fee}: adjudicator paid in full");
        assert_eq!(s.bal(BOB_PERSON), bob, "{outcome}/{fee}: payee");
        assert_eq!(s.bal(ALICE_PERSON), alice, "{outcome}/{fee}: payer");
        assert_eq!((s.bal("paymaster"), s.bal(FUND)), (50, 50), "{outcome}/{fee}");
    }
}

/// A sealed ruling says in public only that the price was divided. The
/// paymaster learns how from its own sealed copy, and what it then says in
/// public is as coarse as the ruling.
#[tokio::test]
async fn a_sealed_split_is_paid_from_the_paymasters_copy_and_nothing_public_says_how() {
    let s = setup();
    let id = s.committed("s1").await;
    s.evidence(&id, "ev_d", BOB, "dispute");
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "fee": "escrow", "reasoning": "six of ten were shown", "late_party": "none", "partial": true }));
    let on_record = s.chain.entry(&record::writer_path(&id, JUDGE), "ruling").unwrap().to_string();
    assert!(!on_record.contains("30.00") && !on_record.contains("six of ten"), "{on_record}");

    let before = s.bal(ALICE_PERSON);
    let e = s.look(&id).await;
    assert_eq!((e.state.as_str(), e.outcome.as_deref(), e.refused.as_deref()), ("settled", Some("ruled:split"), None));
    assert_eq!((s.bal(BOB_PERSON), s.bal(ALICE_PERSON) - before, s.bal(JUDGE)), (3_000, 2_000, 500));
    // In public: `settled` with `ruled`, and no more from the route.
    assert_eq!(s.my_entry(&id, "settled"), Some(json!({ "v": 1, "id": id, "outcome": "ruled" })));
    assert_eq!(public_view(&e), json!({ "id": id, "state": "settled", "outcome": "ruled" }));
    assert_eq!(look_view(&e), json!({ "state": "settled" }));
    // What it opened is kept with the agreement, never shown publicly.
    let kept: Value = serde_json::from_str(e.ruling.as_deref().unwrap()).unwrap();
    assert_eq!((kept["split"].clone(), kept["reasoning"].clone()), (json!({ "payee": "30.00", "payer": "20.00" }), json!("six of ten were shown")));
}

/// A sealed ruling the paymaster cannot carry out moves no money, and the
/// agreement says why where anyone who asks about it can see.
#[tokio::test]
async fn a_sealed_ruling_that_contradicts_itself_or_does_not_add_up_is_refused() {
    let split = |a: &str, b: &str| json!({ "outcome": "split", "split": { "payee": a, "payer": b }, "fee": "escrow", "reasoning": "x" });
    let s = setup();
    let other_key = chain::seal::SealKey::from_secret([9u8; 64]);
    let good = |id: &str| s.seal_ruling(id, split("30.00", "20.00"));
    type Spoil<'a> = Box<dyn Fn(&str) -> Value + 'a>;
    let cases: Vec<(&str, &str, Spoil)> = vec![
        // The amounts do not add up to the 50.00 held.
        ("n1", "ruling_does_not_add_up", Box::new(|id| s.seal_ruling(id, split("30.00", "30.00")))),
        ("n2", "ruling_does_not_add_up", Box::new(|id| s.seal_ruling(id, split("30.00", "19.99")))),
        ("n3", "ruling_does_not_add_up", Box::new(|id| s.seal_ruling(id, split("thirty", "20.00")))),
        // The record says the payee won; the sealed copy divides the price.
        ("c1", "ruling_contradiction", Box::new(|id| {
            let mut e = good(id);
            e["outcome"] = json!("payee");
            e
        })),
        // The record says divided; the sealed copy gives the payee all of it.
        ("c2", "ruling_contradiction", Box::new(|id| {
            let mut e = s.seal_ruling(id, json!({ "outcome": "payee", "fee": "escrow", "reasoning": "x" }));
            e["outcome"] = json!("split");
            e
        })),
        ("c3", "ruling_contradiction", Box::new(|id| s.seal_ruling(id, split("50.00", "0.00")))),
        // A ruling sealed for another agreement, copied here.
        ("c4", "ruling_contradiction", Box::new(|id| {
            let mut e = s.seal_ruling(&aid("elsewhere"), split("30.00", "20.00"));
            e["id"] = json!(id);
            e
        })),
        // The paymaster's copy is not the one the commitment is over.
        ("m1", "ruling_commitment_mismatch", Box::new(|id| {
            let mut e = good(id);
            e["sealed"]["paymaster"] = s.seal_ruling(id, split("45.00", "5.00"))["sealed"]["paymaster"].clone();
            e
        })),
        // Sealed to a key this paymaster does not hold; and no copy at all.
        ("u1", "ruling_unreadable", Box::new(|id| {
            let plain = json!({ "v": 2, "id": id, "salt": "x", "outcome": "payer", "fee": "escrow", "reasoning": "x" });
            chain::ruling::compose(&plain, &json!({}), None, &other_key.public_b64()).unwrap()
        })),
        ("u2", "ruling_unreadable", Box::new(|id| json!({ "v": 2, "id": id, "outcome": "payee" }))),
        // `v: 2` with the amounts in the clear and nothing sealed is not read as a v1 ruling.
        ("u3", "ruling_unreadable", Box::new(|id| json!({ "v": 2, "id": id, "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" } }))),
    ];
    for (tag, code, spoil) in &cases {
        let id = s.committed(tag).await;
        s.evidence(&id, "ev_d", ALICE, "dispute");
        let held = (s.bal(ALICE_PERSON), s.bal(BOB_PERSON), s.bal(JUDGE));
        s.chain.put(&record::writer_path(&id, JUDGE), "ruling", JUDGE, spoil(&id));
        let e = s.look(&id).await;
        assert_eq!((e.state.as_str(), e.refused.as_deref()), ("disputed", Some(*code)), "{tag}");
        assert_eq!((s.bal(ALICE_PERSON), s.bal(BOB_PERSON), s.bal(JUDGE)), held, "{tag}: no money moved");
        assert!(s.my_entry(&id, "settled").is_none(), "{tag}");
        assert_eq!(public_view(&e), json!({ "id": id, "state": "disputed", "outcome": null, "refused": code }), "{tag}");
        assert_eq!(look_view(&e), json!({ "state": "disputed", "refused": code }), "{tag}");

        // The adjudicator writes a ruling that can be carried out: it is.
        s.chain.put(&record::writer_path(&id, JUDGE), "ruling", JUDGE, good(&id));
        let e = s.look(&id).await;
        assert_eq!((e.state.as_str(), e.outcome.as_deref(), e.refused.as_deref()), ("settled", Some("ruled:split"), None), "{tag}");
        assert_eq!(s.bal(BOB_PERSON) - held.1, 3_000, "{tag}");
    }
}

/// A ruling the paymaster refuses is no ruling: once the window has passed
/// the parties can still name another adjudicator, whose ruling settles it.
#[tokio::test]
async fn a_refused_ruling_does_not_keep_the_parties_from_replacing_the_adjudicator() {
    let s = setup();
    const JUDGE2: &str = "judge2@dsp.test";
    s.db.with(|c| Ok(set_flags(c, JUDGE2, "USD", None, Some(true))?)).unwrap();
    let id = s.committed("rr").await;
    s.evidence(&id, "ev_d", ALICE, "dispute");
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "30.00" }, "fee": "escrow", "reasoning": "x" }));
    for (eid, who) in [("ev_n1", ALICE), ("ev_n2", BOB)] {
        s.evidence_with(&id, eid, who, json!({ "kind": "replace_adjudicator", "adjudicator": JUDGE2 }));
    }
    assert_eq!(s.look(&id).await.refused.as_deref(), Some("ruling_does_not_add_up"));
    assert_eq!(s.db.with(|c| get(c, &id)).unwrap().unwrap().adjudicator, JUDGE, "not before the window has passed");
    s.chain.advance(WINDOW + 60);
    s.look(&id).await;
    assert_eq!(s.db.with(|c| get(c, &id)).unwrap().unwrap().adjudicator, JUDGE2);
    s.sealed_ruling(&id, JUDGE2, json!({ "outcome": "payee", "fee": "escrow", "reasoning": "x" }));
    let e = s.look(&id).await;
    assert_eq!((e.state.as_str(), e.outcome.as_deref(), e.refused.as_deref()), ("settled", Some("ruled:payee"), None));
    assert_eq!((s.bal(JUDGE), s.bal(JUDGE2)), (0, 500));
}

#[tokio::test]
async fn an_unresponsive_adjudicator_can_be_replaced_but_only_by_both_parties() {
    let s = setup();
    const JUDGE2: &str = "judge2@dsp.test";
    let nominate = |id: &str, eid: &str, who: &str, pick: &str| s.evidence_with(id, eid, who, json!({ "kind": "replace_adjudicator", "adjudicator": pick }));
    let adjudicator = |id: &str| s.db.with(|c| get(c, id)).unwrap().unwrap().adjudicator;

    // Not disputed at all: there is no adjudicator to replace.
    let quiet = s.committed("j1").await;
    // Disputed, both parties naming the same replacement.
    let id = s.committed("j2").await;
    // Disputed, only one party naming one; and the two naming different ones.
    let only_one = s.committed("j3").await;
    let disagree = s.committed("j4").await;
    for i in [&id, &only_one, &disagree] {
        s.evidence(i, "ev_d", ALICE, "dispute");
    }
    for i in [&quiet, &id] {
        nominate(i, "ev_n1", ALICE, JUDGE2);
        nominate(i, "ev_n2", BOB, JUDGE2);
    }
    nominate(&only_one, "ev_n1", ALICE, JUDGE2);
    nominate(&disagree, "ev_n1", ALICE, JUDGE2);
    nominate(&disagree, "ev_n2", BOB, "judge3@dsp.test");
    s.db.with(|c| Ok(set_flags(c, "judge3@dsp.test", "USD", None, Some(true))?)).unwrap();

    // The ruling window is still open: an adjudicator that is merely
    // deliberating is not swapped out.
    assert_eq!(s.look(&id).await.state, "disputed");
    assert_eq!(adjudicator(&id), JUDGE);
    // The record reaching the end of the window exactly is not past it.
    s.chain.advance(WINDOW);
    s.look(&id).await;
    assert_eq!(adjudicator(&id), JUDGE);
    // A record whose time cannot be read replaces nobody.
    s.chain.advance(60);
    assert_eq!(look(&s.cx_reading(&NoClock(&s.chain)), &id).await.err().unwrap().error, "record_unavailable");
    assert_eq!(adjudicator(&id), JUDGE);
    // The replacement has to be payable here, as the first had to be.
    s.look(&id).await;
    assert_eq!(adjudicator(&id), JUDGE);
    assert!(s.my_entry(&id, "adjudicator").is_none());
    s.db.with(|c| Ok(set_flags(c, JUDGE2, "USD", None, Some(true))?)).unwrap();

    // ONE party nominating is not enough — otherwise either side could shop
    // for a friendlier adjudicator on its own. Nor are two different picks.
    s.look(&only_one).await;
    assert_eq!(adjudicator(&only_one), JUDGE);
    s.look(&disagree).await;
    assert_eq!(adjudicator(&disagree), JUDGE);
    s.look(&quiet).await;
    assert_eq!((adjudicator(&quiet).as_str(), s.state(&quiet).as_str()), (JUDGE, "committed"));

    // Both agreeing, after the window: the swap takes effect, and the
    // paymaster says so on the record.
    let e = s.look(&id).await;
    assert_eq!((e.adjudicator.as_str(), e.state.as_str()), (JUDGE2, "disputed"));
    assert_eq!(s.my_entry(&id, "adjudicator"), Some(json!({ "v": 1, "id": id, "from": JUDGE, "to": JUDGE2 })));
    s.look(&id).await;
    assert_eq!(s.chain.count(&record::writer_path(&id, ME), "adjudicator"), 1, "once");

    // The one that never ruled is no longer who the agreement names: its
    // ruling now is not acted on.
    s.ruling(&id, JUDGE, json!({ "outcome": "payer" }));
    assert_eq!(s.look(&id).await.state, "disputed");
    // And the fee follows the work: the replacement rules and is paid.
    s.ruling(&id, JUDGE2, json!({ "outcome": "payee", "fee": "escrow" }));
    let e = s.look(&id).await;
    assert_eq!(e.outcome.as_deref(), Some("ruled:payee"));
    assert_eq!(s.bal(JUDGE2), 500, "the replacement is paid the fee");
    assert_eq!(s.bal(JUDGE), 0, "the one that never ruled gets nothing");
    assert_eq!(s.bal(BOB_PERSON), 5_000);
}

/// A ruling the first adjudicator did write, even late, is honoured ahead of
/// any replacement.
#[tokio::test]
async fn an_adjudicator_that_has_ruled_is_not_replaced() {
    let s = setup();
    s.db.with(|c| Ok(set_flags(c, "judge2@dsp.test", "USD", None, Some(true))?)).unwrap();
    let id = s.committed("k1").await;
    s.evidence(&id, "ev_d", ALICE, "dispute");
    s.look(&id).await;
    s.chain.advance(WINDOW + 60);
    for (eid, who) in [("ev_n1", ALICE), ("ev_n2", BOB)] {
        s.evidence_with(&id, eid, who, json!({ "kind": "replace_adjudicator", "adjudicator": "judge2@dsp.test" }));
    }
    s.ruling(&id, JUDGE, json!({ "outcome": "payee" }));
    let e = s.look(&id).await;
    assert_eq!((e.adjudicator.as_str(), e.outcome.as_deref()), (JUDGE, Some("ruled:payee")));
    assert_eq!(s.bal(JUDGE), 500);
}

fn bare_agreement(state: &str, span: Option<i64>) -> Agreement {
    Agreement {
        id: "x".into(), state: state.into(), payer: "p".into(), payee: "q".into(),
        payer_account: "pa".into(), payee_account: "qa".into(), manager: "m".into(),
        adjudicator: "j".into(), price_minor: 5_000, paymaster_fee_minor: 50,
        adjudicator_fee_minor: 500, contribution_minor: 50, contribution_recipient: None,
        currency: "USD".into(), committed_at: 0, committed_time: 1_000, disputed_time: None,
        latest_deadline_at: span.map(|s| 1_000 + s), settled_at: None, outcome: None,
        ruling: None, refused: None,
    }
}

#[test]
fn the_backstop_scales_with_the_agreement_but_is_bounded_and_paused_by_a_dispute() {
    // `span` is the agreement's length in seconds: its latest deadline minus
    // the record's time at the commit (1000 here). The backstop runs from the
    // deadline.
    let due = |state: &str, span: Option<i64>| backstop_due(&bare_agreement(state, span)).map(|d| d - 1_000 - span.unwrap_or(0));
    // A six-hour agreement wants 12h, but the floor holds it at 24h — a
    // short job must not get a short backstop.
    assert_eq!(due("committed", Some(6 * 3600)), Some(86_400));
    // A 60-day agreement wants 120 days; the ceiling caps it at 30.
    assert_eq!(due("committed", Some(60 * 86_400)), Some(30 * 86_400));
    // In between, it really does scale: 10 days -> 20.
    assert_eq!(due("committed", Some(10 * 86_400)), Some(20 * 86_400));
    // No deadline in the terms: the floor, from the commit.
    assert_eq!(due("committed", None), Some(86_400));
    // A deadline that was already past at the commit is a zero-length
    // agreement, not a negative one.
    assert_eq!(due("committed", Some(-500)), Some(86_400));

    // THE SAFETY PROPERTY: a dispute suspends it entirely. Otherwise
    // attacking the adjudicator would be a way to run the clock out and
    // collect half of what you were going to lose.
    assert_eq!(due("disputed", Some(6 * 3600)), None);
    assert_eq!(due("settled", Some(6 * 3600)), None);
}

/// The deadline must actually SURVIVE the commit. `backstop_due` was correct
/// all along and its unit test passed, but nothing ever sent
/// `latest_deadline_at`, so every real agreement fell through to the floor
/// (browserid-pay-usj3). This one goes through `commit`.
#[tokio::test]
async fn a_long_agreement_gets_a_long_backstop_through_the_commit_path() {
    let s = setup();
    let ten_days = 10 * 86_400;
    let money = money_part("long", Some(T0 + ten_days));
    let id = s.agree_on(proposal_for(&money));
    // The record has moved on a little by the time of the commit.
    s.chain.advance(600);
    let e = commit(&s.cx(), request_for(&s.grant(), &id, money)).await.unwrap();
    assert_eq!(e.latest_deadline_at, Some(T0 + ten_days), "the deadline reached the paymaster");
    assert_eq!(e.committed_time, T0 + 600, "and so did the record's time at the commit");
    // Just under ten days of agreement: twice that after the deadline.
    assert_eq!(backstop_due(&e), Some(T0 + ten_days + 2 * (ten_days - 600)));
    // Without a deadline, the floor.
    let bare = s.committed("bare").await;
    let e = s.db.with(|c| get(c, &bare)).unwrap().unwrap();
    assert_eq!(backstop_due(&e), Some(T0 + 600 + 86_400));
}

/// Nothing is committed when the record cannot say what time it is.
#[tokio::test]
async fn a_commit_fails_closed_without_the_records_time() {
    let s = setup();
    let id = s.agree("blind");
    assert_eq!(refused(&s.cx_reading(&NoClock(&s.chain)), request(&s.grant(), "blind")).await, "record_unavailable");
    assert_eq!(s.bal(ALICE_PERSON), 100_000);
    assert!(s.db.with(|c| get(c, &id)).unwrap().is_none());
}

#[tokio::test]
async fn the_sweep_only_splits_agreements_whose_backstop_has_fallen_due_and_that_nobody_acted_on() {
    let s = setup();
    // One still running, one abandoned, and two that somebody did act on
    // without ever telling the paymaster to look: a dispute and an
    // acknowledgement that are on the record all the same.
    let old = s.committed("old").await;
    let disputed = s.committed("disputed").await;
    let acknowledged = s.committed("acked").await;
    let money = money_part("fresh", Some(T0 + 86_400 + 3600));
    let fresh = s.agree_on(proposal_for(&money));
    commit(&s.cx(), request_for(&s.grant(), &fresh, money)).await.unwrap();
    s.evidence(&disputed, "ev_d", BOB, "dispute");
    s.evidence(&acknowledged, "ev_a", ALICE, "acknowledgement");

    // All committed when the record said T0. With no deadline of their own
    // the backstop is the one-day floor, so it falls due at T0 + a day.
    // Exactly then it has not yet passed.
    s.chain.advance(BACKSTOP_FLOOR_SECS);
    assert!(sweep_due(&s.cx()).await.is_empty(), "due is not yet past");
    for id in [&old, &disputed, &acknowledged, &fresh] {
        assert_eq!(s.state(id), "committed");
    }
    // A record that cannot give its time splits nothing.
    s.chain.advance(1);
    assert!(sweep_due(&s.cx_reading(&NoClock(&s.chain))).await.is_empty());
    assert_eq!(s.state(&old), "committed");

    let (payer_before, payee_before) = (s.bal(ALICE_PERSON), s.bal(BOB_PERSON));
    let swept = sweep_due(&s.cx()).await;
    assert_eq!(swept, vec![old.clone()], "only the abandoned one");
    assert_eq!(s.state(&fresh), "committed", "a live agreement is untouched");
    // THE SAFETY PROPERTY: a dispute suspends the backstop, so attacking the
    // adjudicator cannot run the clock out and collect half.
    assert_eq!(s.state(&disputed), "disputed", "a dispute is never swept");
    let acked = s.db.with(|c| get(c, &acknowledged)).unwrap().unwrap();
    assert_eq!(acked.outcome.as_deref(), Some("acknowledged"), "an acknowledgement on the record is honoured, not split");

    // The abandoned one: the price splits; the 5.00 adjudicator fee goes
    // back to the payer because nobody adjudicated; the paymaster keeps its
    // fee; the contribution is paid as a term of the agreement. (The
    // acknowledged one paid bob 50.00 and returned alice 5.00.)
    let e = s.db.with(|c| get(c, &old)).unwrap().unwrap();
    assert_eq!((e.state.as_str(), e.outcome.as_deref()), ("settled", Some("abandoned")));
    assert_eq!(s.bal(BOB_PERSON) - payee_before, 2_500 + 5_000, "half the price to the payee");
    assert_eq!(s.bal(ALICE_PERSON) - payer_before, 2_500 + 500 + 500, "half back, plus the unused fee");
    assert_eq!((s.bal("paymaster"), s.bal(FUND)), (100, 100));
    assert_eq!(s.my_entry(&old, "settled"), Some(json!({ "v": 1, "id": old, "outcome": "abandoned" })));

    // It is a settlement like any other: it cannot happen twice.
    assert!(sweep_due(&s.cx()).await.is_empty());
    assert_eq!(s.bal(BOB_PERSON) - payee_before, 7_500);
    // And the fresh one's turn comes after its own deadline plus twice its
    // length (a day and an hour).
    s.chain.advance(3600 + 2 * 90_000 - 1);
    assert!(sweep_due(&s.cx()).await.is_empty());
    s.chain.advance(1);
    assert_eq!(sweep_due(&s.cx()).await, vec![fresh]);
}

/// The flags an account has are what the tests above set, read back the way
/// the commit reads them.
#[test]
fn the_fixture_sets_up_who_pays_and_who_is_paid() {
    let s = setup();
    let f = |who: &str| s.db.with(|c| Ok(flags(c, who)?)).unwrap();
    assert_eq!((f(ALICE_PERSON).can_pay, f(ALICE_PERSON).can_be_paid), (true, false));
    assert_eq!((f(BOB_PERSON).can_pay, f(BOB_PERSON).can_be_paid), (false, true));
    assert!(f(JUDGE).can_be_paid && f(FUND).can_be_paid);
    assert_eq!((f(BOB).can_pay, f(BOB).can_be_paid), (false, false), "an agent has no account of its own");
}
