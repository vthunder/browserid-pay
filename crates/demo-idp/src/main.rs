//! demo-idp: the identity provider the local demo runs against.
//!
//! One in-memory issuer key (ML-DSA-44). It speaks the one IdP endpoint the
//! agents need at runtime (`POST /access/mint`, the same contract as the
//! broker) and a handful of `/demo/*` endpoints that stand in for the human
//! consent ceremonies: issue a device credential, sign a warrant, verify a
//! presentation. Everything it signs is accepted by the paymaster and the
//! judge only because they run in dev mode with this issuer pinned.
//!
//! It is also the registry for the grants it signs, for managed agents
//! (browserid-ng registry-api-v1 §5.7, as `browserid-registrar/src/agents.rs`
//! serves it): `POST /api/v1/agents/register` and `/retire` are the manager's
//! lane, with the same bodies, answers and `Proof` header; `GET /status` is
//! the signed status list its warrants and registrations name. A person
//! cutting an agent or a grant off is `POST /demo/revoke`, in place of the
//! account page. `/demo/verify` checks every status bit, so a revoked agent's
//! presentation stops verifying there.

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::{get, post}, Json, Router};
use axum::{body::Bytes, http::HeaderMap};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use browserid_core::chain::{check_passable, AgentRegistration};
use browserid_core::device::{
    AccessCert, AccessRequest, Binding, DeviceCert, Holder, HolderMatcher, Purpose, ScopeEntry, Warrant,
};
use browserid_core::identity::identity_eq;
use browserid_core::status::{StatusList, StatusListToken};
use browserid_core::{KeyPair, StatusRef};
use browserid_rp::{StatusCache, Verifier};
use chrono::Duration;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const REGISTER_PATH: &str = "/api/v1/agents/register";
const RETIRE_PATH: &str = "/api/v1/agents/retire";
/// The `typ` of a registry request proof (registry-api-v1 §4.4).
const PROOF_TYP: &str = "browserid-registry-proof-v1";
const PROOF_IAT_WINDOW_SECONDS: i64 = 300;
/// How many status bits the demo's list has.
const STATUS_CAPACITY: u64 = 1 << 16;

struct Idp {
    domain: String,
    origin: String,
    key: KeyPair,
    /// One config key per grantor, so a grantor's warrants share a config cert.
    config_keys: Mutex<HashMap<String, KeyPair>>,
    status_idx: Mutex<u64>,
    holders: Mutex<u64>,
    /// The registry's side: the warrants it signed (a registry registers
    /// agents only under a grant it holds), the status bits that are set,
    /// one registration per (grantor, manager, agent), and the proof `jti`s
    /// already used.
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    held: HashSet<String>,
    revoked: HashSet<u64>,
    registrations: HashMap<(String, String, String), (u64, String)>,
    jtis: HashSet<String>,
}

impl Idp {
    fn status_uri(&self) -> String {
        format!("{}/status", self.origin)
    }
    /// A registration's `iss` and the status list's: the host of the status
    /// URI, port dropped (core's rule).
    fn registry_host(&self) -> &str {
        self.domain.rsplit_once(':').map_or(self.domain.as_str(), |(h, _)| h)
    }
    fn next_status_idx(&self) -> u64 {
        let mut i = self.status_idx.lock().unwrap();
        *i += 1;
        *i
    }
    /// The current status list, signed with the issuer key.
    fn status_list(&self) -> browserid_core::Result<StatusListToken> {
        let revoked: Vec<u64> = self.registry.lock().unwrap().revoked.iter().copied().collect();
        StatusListToken::create(self.registry_host(), &self.status_uri(), &StatusList::from_revoked(revoked, STATUS_CAPACITY), &self.key)
    }
}

type App = Arc<Idp>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let port: u16 = std::env::var("DEMO_IDP_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3900);
    let domain = format!("127.0.0.1:{port}");
    let idp = Arc::new(Idp {
        origin: format!("http://{domain}"),
        domain,
        key: KeyPair::generate(),
        config_keys: Mutex::new(HashMap::new()),
        status_idx: Mutex::new(1),
        holders: Mutex::new(1),
        registry: Mutex::default(),
    });
    let router = Router::new()
        .route("/demo/issuer", get(issuer))
        .route("/demo/credential", post(credential))
        .route("/demo/grant", post(grant))
        .route("/demo/verify", post(verify))
        .route("/demo/revoke", post(revoke))
        .route("/access/mint", post(access_mint))
        .route(REGISTER_PATH, post(register))
        .route(RETIRE_PATH, post(retire))
        .route("/status", get(status))
        .with_state(idp.clone());
    tracing::info!(domain = %idp.domain, key_id = %idp.key.public_key().key_id(), "demo-idp listening");
    axum::serve(tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?, router).await?;
    Ok(())
}

fn bad(msg: impl Into<String>) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg.into() }))).into_response()
}

async fn issuer(State(idp): State<App>) -> Json<Value> {
    Json(json!({ "domain": idp.domain, "origin": idp.origin, "public_key": idp.key.public_key().to_typed() }))
}

#[derive(Deserialize)]
struct CredentialReq {
    identity: String,
    /// Also issue a config (authorization) cert and key on the same holder:
    /// what a manager signs agent records with.
    #[serde(default)]
    config: bool,
}

fn stored_key(kp: &KeyPair) -> String {
    format!("mldsa44:{}", URL_SAFE_NO_PAD.encode(kp.secret_bytes()))
}

/// A device credential for `identity` in the shape `@browserid-ng/agent` and
/// `browserid-agent` load: seed + authentication-purpose device cert + idp.
async fn credential(State(idp): State<App>, Json(r): Json<CredentialReq>) -> axum::response::Response {
    let device_kp = KeyPair::generate();
    let n = { let mut h = idp.holders.lock().unwrap(); *h += 1; *h };
    let holder = Holder::new(format!("ag.demo{n}")).unwrap();
    let cert = match DeviceCert::create(
        &idp.domain, &device_kp.public_key(), Purpose::Authentication, holder.clone(),
        vec![r.identity.clone()], Duration::days(90), &idp.key, None,
    ) {
        Ok(c) => c,
        Err(e) => return bad(e.to_string()),
    };
    let mut out = json!({
        "device_key": stored_key(&device_kp),
        "agent_device_cert": cert.encoded(),
        "idp": idp.origin,
        "identity": r.identity,
        "holder": holder,
    });
    if r.config {
        // The key this identity signs its own grants with, here and in
        // `/demo/grant`: one per identity.
        let config_kp = {
            let mut m = idp.config_keys.lock().unwrap();
            m.entry(r.identity.clone()).or_insert_with(KeyPair::generate).clone()
        };
        let config_cert = match DeviceCert::create(
            &idp.domain, &config_kp.public_key(), Purpose::Authorization, holder,
            vec![r.identity.clone()], Duration::days(90), &idp.key, None,
        ) {
            Ok(c) => c,
            Err(e) => return bad(e.to_string()),
        };
        out["config_key"] = json!(stored_key(&config_kp));
        out["config_cert"] = json!(config_cert.encoded());
    }
    Json(out).into_response()
}

#[derive(Deserialize)]
struct GrantReq {
    grantor: String,
    grantee: String,
    audience: String,
    scopes: Vec<ScopeEntry>,
    /// Holder matcher the grant binds to (the grantee's device holder, or a
    /// namespace such as `ag.*`). Default: any holder.
    #[serde(default)]
    holder: Option<String>,
}

/// Stand-in for the consent card: sign a v2 warrant as `grantor` with a
/// config cert this IdP issued for them. Returns the `warrant~config_cert`
/// pair the agent SDKs store.
async fn grant(State(idp): State<App>, Json(r): Json<GrantReq>) -> axum::response::Response {
    let config_kp = {
        let mut m = idp.config_keys.lock().unwrap();
        m.entry(r.grantor.clone()).or_insert_with(KeyPair::generate).clone()
    };
    let config_cert = match DeviceCert::create(
        &idp.domain, &config_kp.public_key(), Purpose::Authorization, Holder::new("br.demo").unwrap(),
        vec![r.grantor.clone()], Duration::days(90), &idp.key, None,
    ) {
        Ok(c) => c,
        Err(e) => return bad(e.to_string()),
    };
    let idx = idp.next_status_idx();
    let matcher = HolderMatcher::new(r.holder.clone().unwrap_or_else(|| "*".into())).unwrap();
    let warrant = match Warrant::create_v2(
        &r.grantor, &r.grantee, Binding::Holder { matcher }, &r.audience, r.scopes, Duration::days(30), &config_kp,
        StatusRef { uri: idp.status_uri(), idx },
    ) {
        Ok(w) => w,
        Err(e) => return bad(e.to_string()),
    };
    idp.registry.lock().unwrap().held.insert(warrant.encoded().to_string());
    Json(json!({
        "warrant": warrant.encoded(),
        "config_cert": config_cert.encoded(),
        "pair": format!("{}~{}", warrant.encoded(), config_cert.encoded()),
        "audience": r.audience,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct MintReq {
    device_cert: String,
    access_request: String,
}

/// `POST /access/mint` — the broker's contract, minus the registry: verify
/// the device cert is ours and the access request is signed by its key, then
/// certify the fresh access key for the requested identity.
async fn access_mint(State(idp): State<App>, Json(r): Json<MintReq>) -> axum::response::Response {
    let device_cert = match DeviceCert::parse(&r.device_cert) { Ok(c) => c, Err(e) => return bad(e.to_string()) };
    if let Err(e) = device_cert.verify(&idp.key.public_key()) { return bad(format!("device cert: {e}")); }
    if device_cert.purpose() != Purpose::Authentication { return bad("not an authentication cert"); }
    let areq = match AccessRequest::parse(&r.access_request) { Ok(a) => a, Err(e) => return bad(e.to_string()) };
    if let Err(e) = areq.verify(device_cert.public_key()) { return bad(format!("access request: {e}")); }
    let c = areq.claims();
    if !device_cert.authorizes_identity(&c.identity) { return bad("device cert not authorized for this identity"); }
    let cert = match AccessCert::create(&idp.domain, &c.identity, c.holder.clone(), &c.access_key, Duration::hours(24), &idp.key, None) {
        Ok(c) => c,
        Err(e) => return bad(e.to_string()),
    };
    Json(json!({ "success": true, "access_cert": cert.encoded(), "email": c.identity })).into_response()
}

#[derive(Deserialize)]
struct VerifyReq {
    presentation: String,
    audience: String,
}

/// What the hosted verifier would answer, for bundles this IdP issued: four
/// objects, or a managed agent's seven. Every status bit is checked against
/// the current list. `email` is the grantor (with a chain, the owner),
/// `grantee` the acting identity (the agent), `manager` who passed the grant
/// on, and `scopes` the entries that bind the caller, parameters included:
/// the innermost record's.
async fn verify(State(idp): State<App>, Json(r): Json<VerifyReq>) -> Json<Value> {
    let list = match idp.status_list() {
        Ok(l) => l,
        Err(e) => return Json(json!({ "ok": false, "reason": format!("status list: {e}") })),
    };
    let cache = Arc::new(StatusCache::new());
    cache.insert(&idp.status_uri(), list);
    // The registry is this IdP under its host name: the same key.
    let v = Verifier::new(r.audience)
        .trust_issuer(idp.domain.clone(), idp.key.public_key())
        .trust_issuer(idp.registry_host().to_string(), idp.key.public_key())
        .with_status_cache(cache);
    match v.verify(&r.presentation) {
        Ok(id) => Json(json!({
            "ok": true, "email": id.email, "grantee": id.grantee, "manager": id.manager, "issuer": id.issuer,
            "scopes": id.scope_entries,
        })),
        Err(e) => Json(json!({ "ok": false, "reason": e.to_string() })),
    }
}

/// `GET /status`: the signed status list.
async fn status(State(idp): State<App>) -> axum::response::Response {
    match idp.status_list() {
        Ok(l) => ([(axum::http::header::CONTENT_TYPE, "application/jwt")], l.encoded().to_string()).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ---- the registry's side of managed agents (registry-api-v1 §5.7) ------------

/// A refusal in the registry API's shape: `{ error, reason?, error_description }`.
fn refuse(status: StatusCode, error: &str, reason: Option<&str>, description: impl Into<String>) -> axum::response::Response {
    let mut body = json!({ "error": error, "error_description": description.into() });
    if let Some(r) = reason {
        body["reason"] = json!(r);
    }
    (status, Json(body)).into_response()
}
fn invalid_proof(d: &str) -> axum::response::Response {
    refuse(StatusCode::UNAUTHORIZED, "invalid_proof", None, d)
}
fn not_found() -> axum::response::Response {
    refuse(StatusCode::NOT_FOUND, "not_found", None, "not found")
}

/// The manager's lane (§4.4): the body carries its authentication cert and
/// the `Proof` header is a JWS under that cert's key, over this method, this
/// endpoint and these body bytes, used once. Returns the cert.
fn manager_cert(idp: &Idp, headers: &HeaderMap, path: &str, body: &[u8], cert_jws: &str) -> Result<DeviceCert, axum::response::Response> {
    let raw = headers.get("proof").and_then(|v| v.to_str().ok()).ok_or_else(|| invalid_proof("missing Proof header"))?;
    let parts: Vec<&str> = raw.trim().split('.').collect();
    let [h, c, sig] = parts[..] else { return Err(invalid_proof("proof is not a compact JWS")) };
    let decode = |p: &str| URL_SAFE_NO_PAD.decode(p).ok();
    let json_of = |p: &str| decode(p).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let (Some(header), Some(claims), Some(sig)) = (json_of(h), json_of(c), decode(sig)) else {
        return Err(invalid_proof("bad proof encoding"));
    };
    let cert = DeviceCert::parse(cert_jws).map_err(|e| refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_cert", Some("cert_malformed"), format!("device_cert: {e}")))?;
    let key = cert.public_key();
    if header["typ"] != PROOF_TYP {
        return Err(invalid_proof("wrong proof typ"));
    }
    if header["kid"] != key.kid().as_str() {
        return Err(invalid_proof("the Proof key is not the carried cert's"));
    }
    if header["alg"] != key.algorithm().jws_alg() {
        return Err(invalid_proof("proof alg does not match the key's algorithm"));
    }
    if key.verify(format!("{h}.{c}").as_bytes(), &sig).is_err() {
        return Err(invalid_proof("proof signature does not verify"));
    }
    if claims["htm"] != "POST" {
        return Err(invalid_proof("htm does not match the request method"));
    }
    if claims["htu"] != format!("{}{path}", idp.origin).as_str() {
        return Err(invalid_proof("htu does not match this endpoint"));
    }
    if !claims["iat"].as_i64().is_some_and(|t| (t - chrono::Utc::now().timestamp()).abs() <= PROOF_IAT_WINDOW_SECONDS) {
        return Err(invalid_proof("iat outside the acceptance window"));
    }
    if claims["bh"] != URL_SAFE_NO_PAD.encode(Sha256::digest(body)).as_str() {
        return Err(invalid_proof("bh does not match the request body"));
    }
    let Some(jti) = claims["jti"].as_str().filter(|j| !j.is_empty()) else { return Err(invalid_proof("empty jti")) };
    if !idp.registry.lock().unwrap().jtis.insert(format!("{}:{jti}", key.kid())) {
        return Err(invalid_proof("proof already used"));
    }
    // The validity bar: a cert this IdP issued, for signing in.
    if cert.verify(&idp.key.public_key()).is_err() || cert.is_expired() {
        return Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_cert", Some("cert_invalid"), "device_cert: not a live cert of this issuer"));
    }
    if cert.purpose() != Purpose::Authentication {
        return Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_cert", Some("cert_purpose"), "device_cert: not an authentication cert"));
    }
    Ok(cert)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterReq {
    device_cert: String,
    warrant: String,
    agent: String,
}

/// `POST /api/v1/agents/register`: register one agent under one manager
/// grant. Answers `{ registration }`, the same one when asked again.
async fn register(State(idp): State<App>, headers: HeaderMap, body: Bytes) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<RegisterReq>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request", None, "bad request body");
    };
    let cert = match manager_cert(&idp, &headers, REGISTER_PATH, &body, &req.device_cert) { Ok(c) => c, Err(r) => return r };
    let invalid_warrant = |reason: &str, d: String| refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_warrant", Some(reason), d);

    // The warrant is one this registry holds, on its own list.
    let Ok(warrant) = Warrant::parse(&req.warrant) else { return not_found() };
    let claims = warrant.claims();
    let Some(st) = claims.status.clone().filter(|s| s.uri == idp.status_uri()) else { return not_found() };
    let mut reg = idp.registry.lock().unwrap();
    if !reg.held.contains(&req.warrant) {
        return not_found();
    }
    // The cert names this manager, on a holder the grant covers.
    let covered = claims.holder_matcher().is_some_and(|m| m.matches(cert.holder()));
    if !cert.authorizes_identity(&claims.grantee) || !covered {
        return refuse(StatusCode::FORBIDDEN, "forbidden", Some("not_manager"), "the carried cert is not the grant's grantee on a holder the grant covers");
    }
    if warrant.is_expired() || reg.revoked.contains(&st.idx) {
        return invalid_warrant("grant_not_live", "the grant is expired or revoked".into());
    }
    // It may be passed on: `manage:agents` bare, no `as:` scope, an exact
    // grantee, one holder entry.
    if let Err(e) = check_passable(claims) {
        return invalid_warrant("not_passable", e.to_string());
    }
    if identity_eq(&req.agent, &claims.grantor) {
        return invalid_warrant("agent_is_grantor", "the grantor's own address cannot be a managed agent".into());
    }
    let key = (claims.grantor.clone(), claims.grantee.clone(), req.agent.clone());
    if let Some((idx, jws)) = reg.registrations.get(&key) {
        if reg.revoked.contains(idx) {
            return refuse(StatusCode::CONFLICT, "conflict", Some("agent_revoked"), "this agent's registration under this manager was revoked or retired");
        }
        return Json(json!({ "registration": jws })).into_response();
    }
    let idx = idp.next_status_idx();
    let signed = AgentRegistration::create(idp.registry_host(), &claims.grantor, &claims.grantee, &req.agent, StatusRef { uri: st.uri, idx }, &idp.key);
    match signed {
        Ok(r) => {
            reg.registrations.insert(key, (idx, r.encoded().to_string()));
            Json(json!({ "registration": r.encoded() })).into_response()
        }
        Err(e) => refuse(StatusCode::BAD_REQUEST, "invalid_request", None, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireReq {
    device_cert: String,
    grantor: String,
    manager: String,
    agent: String,
}

/// `POST /api/v1/agents/retire`: the manager retires a registration it made.
/// Sets the bit, for good; `204`.
async fn retire(State(idp): State<App>, headers: HeaderMap, body: Bytes) -> axum::response::Response {
    let Ok(req) = serde_json::from_slice::<RetireReq>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request", None, "bad request body");
    };
    let cert = match manager_cert(&idp, &headers, RETIRE_PATH, &body, &req.device_cert) { Ok(c) => c, Err(r) => return r };
    if !cert.authorizes_identity(&req.manager) {
        return refuse(StatusCode::FORBIDDEN, "forbidden", Some("not_manager"), "the carried cert does not name the manager");
    }
    let mut reg = idp.registry.lock().unwrap();
    let Some(idx) = reg.registrations.get(&(req.grantor, req.manager, req.agent)).map(|(i, _)| *i) else { return not_found() };
    reg.revoked.insert(idx);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct RevokeReq {
    /// Cut one agent off: the registration for (grantor, manager, agent).
    #[serde(default)]
    grantor: Option<String>,
    #[serde(default)]
    manager: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    /// Or revoke a grant: a warrant this IdP signed (with a manager grant,
    /// every agent under it).
    #[serde(default)]
    warrant: Option<String>,
}

/// Stand-in for the person's account page: set one agent's bit, or a grant's.
async fn revoke(State(idp): State<App>, Json(r): Json<RevokeReq>) -> axum::response::Response {
    let mut reg = idp.registry.lock().unwrap();
    let idx = match (r.warrant, r.grantor, r.manager, r.agent) {
        (Some(w), ..) if reg.held.contains(&w) => Warrant::parse(&w).ok().and_then(|w| w.claims().status.as_ref().map(|s| s.idx)),
        (None, Some(g), Some(m), Some(a)) => reg.registrations.get(&(g, m, a)).map(|(i, _)| *i),
        _ => None,
    };
    let Some(idx) = idx else { return not_found() };
    reg.revoked.insert(idx);
    Json(json!({ "revoked": idx })).into_response()
}
