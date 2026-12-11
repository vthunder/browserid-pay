//! Genesis / regenesis tooling for the browserid-pay SBO database.
//!
//! Modelled on mingo's `mingo genesis` + `deploy/GENESIS.md`, reduced to what
//! this database needs. The chain is **Mode A** (self-signed `sys`, no domain
//! object): dsp.fyi runs no browserid primary, so every identity here
//! (`paymaster@dsp.fyi`, `judge@dsp.fyi`, agents, humans) is a T0 email attributed
//! through the pinned fallback broker (`/sys/trust/brokers`). A `domain.v1`
//! exists to certify T1 (`*@<repo-domain>`) names or to self-certify a
//! repository root of trust, neither of which applies (Identity Spec §Domain
//! Objects, Genesis Spec §Genesis Modes).
//!
//! Subcommands (see `deploy/GENESIS.md` for the runbook):
//!   keygen   — generate the sys key into a mode-600 file (refuses to overwrite)
//!   build    — build `genesis.wire`; prints the genesis hash
//!   submit   — submit a wire batch to TurboDA (AVAIL_TURBODA_KEY from env)
//!   status   — TurboDA submission status (block number once included)
//!   identity — canonical identity + `_sbo` record + daemon repos.json entry
//!   policy-update — re-sign the current root policy with the sys key and
//!                   submit it through the daemon (a governed update; no regenesis)

use anyhow::{bail, Context, Result};
use base64::Engine;
use clap::{Parser, Subcommand};
use sbo_core::crypto::SigningKey;
use sbo_core::presets::{dnssec_self_auth_policy_entries, set_trust_attester, set_trust_brokers, set_trust_dnssec_bar, signed_object};
use sbo_core::wire;
use std::path::{Path, PathBuf};

const TURBO_STAGING: &str = "https://staging.turbo-api.availproject.org";
const TURBO_PROD: &str = "https://turbo-api.availproject.org";
const DEFAULT_DAEMON: &str = "https://da.sandmill.org";

#[derive(Parser)]
#[command(name = "dsp-genesis", about = "browserid-pay SBO database genesis tooling")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Generate the sys signing key into `--out` (mode 600). Refuses to overwrite.
    Keygen {
        #[arg(long, default_value = "~/secure-backup/dsp-sys.key")]
        out: String,
    },
    /// Build the genesis batch.
    Build {
        /// Sys key file (`{"secret_key":"<hex seed>"}`).
        #[arg(long, default_value = "~/secure-backup/dsp-sys.key")]
        key_file: String,
        /// Fallback broker pinned in /sys/trust/brokers.
        #[arg(long, default_value = "browserid.me")]
        broker: String,
        /// Ecosystem contribution recipient published in /sys/contribution.
        #[arg(long, default_value = "fund@dsp.fyi")]
        contribution_recipient: String,
        /// Suggested contribution percentage published in /sys/contribution.
        #[arg(long, default_value = "0.5")]
        contribution_percentage: f64,
        /// An attester key to pin at /sys/trust/attester, as a typed key
        /// (`mldsa44:<base64url>`). Repeat for more than one. The broker's
        /// evidence is not seeded here: the daemon posts `/sys/dnssec/<issuer>`
        /// ahead of the first write that needs it.
        #[arg(long = "attester-key")]
        attester_keys: Vec<String>,
        #[arg(long, default_value = "genesis.wire")]
        out: String,
    },
    /// Submit a wire batch to TurboDA. Reads AVAIL_TURBODA_KEY (and AVAIL_NETWORK
    /// for the endpoint: turing → staging, mainnet → production) from the env.
    Submit {
        #[arg(long, default_value = "genesis.wire")]
        file: String,
    },
    /// Show a TurboDA submission's status (block number once finalized).
    Status { submission_id: String },
    /// Print the canonical identity, the `_sbo.dsp.fyi` TXT record, and the
    /// daemon repos.json entry for a genesis landed at `--block`.
    Identity {
        #[arg(long, default_value = "genesis.wire")]
        file: String,
        #[arg(long)]
        block: u64,
        #[arg(long, default_value = "avail:turing")]
        chain: String,
        #[arg(long, default_value_t = 530)]
        app_id: u32,
        #[arg(long, default_value = "dsp.fyi")]
        domain: String,
        #[arg(long, default_value = DEFAULT_DAEMON)]
        node: String,
    },
    /// Re-sign `/sys/policies/root` (the policy this binary builds) with the sys
    /// key and submit it as an update through the daemon's per-repo submit
    /// (`POST /v1/submit?repo=`). Admin holds `govern` on `/**`, so this is an
    /// ordinary governed write — the way to change policy without a regenesis.
    /// Polls until the daemon serves the new payload.
    /// Print the grants and restrictions browserid-pay needs, as a fragment to
    /// be MERGED into an existing root policy.
    ///
    /// This is what app 506 needs (`browserid-pay-4v59`): agreements now live on
    /// mingo's chain, so browserid-pay must not write `/sys/policies/root` —
    /// that object is mingo's, and replacing it would remove mingo's community
    /// governance, its checkpointer grant and `/u/$owner/**`.
    ///
    /// **The merged policy must be signed by MINGO's sys key, not this one.**
    /// mingo's root policy grants `govern` only to its own sys pubkey, so a
    /// write signed here is refused — the failure is safe but confusing, which
    /// is why `policy-update` now refuses up front.
    PolicyLayer,
    PolicyUpdate {
        #[arg(long, default_value = "~/secure-backup/dsp-sys.key")]
        key_file: String,
        #[arg(long, default_value = DEFAULT_DAEMON)]
        daemon: String,
        #[arg(long, default_value = "sbo+raw://avail:turing:530/")]
        repo: String,
        /// Print the policy and the wire size without submitting.
        #[arg(long)]
        dry_run: bool,
        /// Submit straight to TurboDA (AVAIL_TURBODA_KEY) instead of the daemon.
        #[arg(long)]
        direct: bool,
    },
    /// Verify the chain-enforced contribution floor by submitting a proposal
    /// that BREACHES it and asserting the daemon refuses. A refused write never
    /// reaches the chain, so a passing probe leaves nothing behind. Exits
    /// non-zero if the write is ACCEPTED.
    ///
    /// **Only meaningful once the daemon has synced past the block carrying the
    /// policy.** The daemon validates against its own confirmed state plus the
    /// mempool; while it is replaying, a freshly published policy is neither, so
    /// the OLD policy governs and this probe reports a false failure — and does
    /// leave a junk proposal behind. Check `Processed block N` in the daemon log
    /// against the block `policy-update` reported before trusting a failure.
    PolicyProbe {
        #[arg(long, default_value = "~/secure-backup/dsp-sys.key")]
        key_file: String,
        #[arg(long, default_value = DEFAULT_DAEMON)]
        daemon: String,
        #[arg(long, default_value = "sbo+raw://avail:turing:506/")]
        repo: String,
        /// The record identity the key signs as. The proposal is written at
        /// this identity's own place, `/agreements/<id>/<identity>/`, the only
        /// place the policy lets it create.
        #[arg(long, default_value = "sys")]
        identity: String,
        /// Contribution percentage to claim. The default breaches the 0.01 floor.
        #[arg(long, default_value_t = 0.0)]
        percentage: f64,
        /// Contribution amount to claim. The default breaches the floor.
        #[arg(long, default_value = "0.00")]
        amount: String,
        /// Expect the write to be ACCEPTED (the compliant case) rather than
        /// refused. A junk proposal is left on chain, so use sparingly.
        #[arg(long)]
        expect_accept: bool,
        /// Probe the other rule instead: submit a compliant proposal under
        /// SOMEONE ELSE's place and assert the daemon refuses it. Exits
        /// non-zero if it is accepted.
        #[arg(long)]
        squat: bool,
    },
    /// Republish `/sys/contribution` (the suggested contribution and the
    /// policy-enforced minimum). A governed update like `policy-update`; the
    /// root policy is NOT touched, so run both after changing the floor.
    ContributionUpdate {
        #[arg(long, default_value = "~/secure-backup/dsp-sys.key")]
        key_file: String,
        #[arg(long, default_value = DEFAULT_DAEMON)]
        daemon: String,
        #[arg(long, default_value = "sbo+raw://avail:turing:506/")]
        repo: String,
        #[arg(long, default_value = "fund@dsp.fyi")]
        recipient: String,
        #[arg(long, default_value_t = 0.5)]
        percentage: f64,
        #[arg(long)]
        dry_run: bool,
    },
}

fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).join(rest);
        }
    }
    PathBuf::from(p)
}

/// Accepts either key-file form in use across these repos: JSON
/// `{"secret_key": "<hex>"}` (what `keygen` writes) or the bare `mldsa44:<hex>`
/// export mingo uses. Needed because operating on the shared chain sometimes
/// means signing with mingo's key, which is stored in the other form.
fn load_key(path: &str) -> Result<SigningKey> {
    let path = expand(path);
    let s = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let s = s.trim();
    if s.starts_with("ed25519:") {
        bail!("{}: an Ed25519 key file; protocol v2 keys are `mldsa44:<hex seed>`", path.display());
    }
    let hexs: String = if let Some(h) = s.strip_prefix("mldsa44:") {
        h.trim().to_string()
    } else {
        let v: serde_json::Value = serde_json::from_str(s)
            .context("key file is neither `mldsa44:<hex>` nor JSON")?;
        v["secret_key"].as_str().context("key file missing `secret_key`")?.to_string()
    };
    let raw = hex::decode(hexs.trim())?;
    let arr: [u8; 32] = raw.as_slice().try_into().map_err(|_| anyhow::anyhow!("secret_key must be 32 bytes"))?;
    Ok(SigningKey::from_bytes(&arr))
}

fn pubkey_str(k: &SigningKey) -> String {
    k.public_key().to_string()
}

fn turbo_endpoint() -> String {
    match std::env::var("AVAIL_NETWORK").as_deref() {
        Ok("mainnet") => TURBO_PROD.to_string(),
        _ => TURBO_STAGING.to_string(),
    }
}

fn turbo_key() -> Result<String> {
    std::env::var("AVAIL_TURBODA_KEY").context("AVAIL_TURBODA_KEY not set (source .env)")
}

async fn turbo_submit(data: &[u8]) -> Result<String> {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/submit_raw_data", turbo_endpoint()))
        .header("x-api-key", turbo_key()?)
        .header("Content-Type", "application/octet-stream")
        .body(data.to_vec())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("TurboDA submit failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    let v: serde_json::Value = resp.json().await?;
    v["submission_id"].as_str().map(String::from).context("no submission_id in response")
}

fn encode_repo(repo: &str) -> String {
    // `+` in a query string decodes to a space; the repo selector carries one.
    repo.replace('+', "%2B")
}

/// Submit a wire batch through the daemon (`POST /v1/submit?repo=`): the
/// daemon holds this repo's TurboDA credentials and refreshes any issuer
/// DNSSEC evidence the write needs before it. Returns the submission id.
async fn daemon_submit(daemon: &str, repo: &str, data: &[u8]) -> Result<serde_json::Value> {
    let url = format!("{}/v1/submit?repo={}", daemon.trim_end_matches('/'), encode_repo(repo));
    let resp = reqwest::Client::new()
        .post(&url)
        .header("Content-Type", "application/octet-stream")
        .body(data.to_vec())
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("daemon submit failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    Ok(resp.json().await?)
}

async fn daemon_get_object(daemon: &str, repo: &str, path: &str, id: &str) -> Result<Option<serde_json::Value>> {
    let url = format!(
        "{}/v1/object?repo={}&path={}&id={}",
        daemon.trim_end_matches('/'),
        encode_repo(repo),
        path,
        id
    );
    let resp = reqwest::Client::new().get(&url).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    Ok(Some(resp.error_for_status()?.json().await?))
}

async fn turbo_status(id: &str) -> Result<serde_json::Value> {
    let resp = reqwest::Client::new()
        .get(format!("{}/v1/get_submission_info?submission_id={id}", turbo_endpoint()))
        .header("x-api-key", turbo_key()?)
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("TurboDA status failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    Ok(resp.json().await?)
}

/// The root policy (policy.v2) for this database. See deploy/GENESIS.md
/// ("Policy") for what each grant is for and what it cannot express.
/// The chain-enforced contribution floor: 1 basis point, or at least one cent,
/// whichever is larger. Deliberately tiny — it exists so that "contributes
/// nothing" is not expressible, not to price the ecosystem. The *suggested*
/// contribution (published in `/sys/contribution`, 0.5% by default) is what an
/// agent should actually offer.
const MIN_CONTRIBUTION_PERCENTAGE: f64 = 0.01;
const MIN_CONTRIBUTION_AMOUNT_MINOR: i64 = 1;
/// The same floor as a decimal, for the policy's numeric comparison.
const MIN_CONTRIBUTION_AMOUNT: f64 = 0.01;

/// Minor units as a decimal string (money is carried as decimal strings).
fn fmt_minor_str(minor: i64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// The grants and restrictions that are browserid-pay's OWN — everything that
/// must exist on a chain for agreements to work, and nothing that a general SBO
/// chain already provides (`/sys/names/*`, the DNSSEC fragment, admin `govern`,
/// a user namespace).
///
/// Split out because browserid-pay no longer owns a chain: on app 506 these have
/// to be MERGED INTO mingo's root policy, not written over it
/// (`browserid-pay-4v59`). `policy-layer` prints exactly this fragment.
fn pay_policy_layer() -> serde_json::Value {
    serde_json::json!({
        "grants": [
            { "to": "*", "can": ["post"], "on": "/providers/paymasters/$user/**" },
            { "to": "*", "can": ["post"], "on": "/providers/adjudicators/$user/**" },
            { "to": "*", "can": ["create"], "on": "/agreements/*/$user/**" }
        ],
        "restrictions": [
            { "on": "/providers/**", "require": { "schema": "provider.v1", "max_size": 16384 } },
            { "on": "/agreements/**", "require": { "max_size": 65536 } },
            {
                "on": "/agreements/*/*/",
                "id": "proposal",
                "require": { "fields": [
                    { "pointer": "/contribution/fn", "eq": "max" },
                    { "pointer": "/contribution/amount", "min": MIN_CONTRIBUTION_AMOUNT },
                    { "pointer": "/contribution/percentage", "min": MIN_CONTRIBUTION_PERCENTAGE }
                ]}
            }
        ]
    })
}

/// Canonical JSON (JCS): keys sorted, no whitespace, an integral float
/// printed as an integer. The same form the SDK and the other crates hash.
fn canonical(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => serde_json::to_string(other).unwrap(),
    }
}

/// An agreement's id: `agr_` + base64url (no padding) of the SHA-256 of the
/// proposal payload's canonical JSON.
fn agreement_id(proposal: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(canonical(proposal).as_bytes());
    format!("agr_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest))
}

/// The proposal `policy-probe` writes, and where: at the proposer's own place
/// under the id the payload hashes to. Returns `(path, payload)`. `probe`
/// marks it as a probe and makes each run's payload, and so its id, distinct.
/// It has the shape of a real proposal (the paymaster and the adjudicator are
/// named by record identity) but its only party is the proposer and it lapses
/// at once, so nothing can come of it.
fn probe_proposal(proposer: &str, amount: &str, percentage: f64, probe: u64) -> (String, serde_json::Value) {
    let proposal = serde_json::json!({
        "v": 1, "mode": "commitment", "commitment": "sha256:probe", "probe": probe,
        "parties": { "proposer": proposer, "acceptor": proposer },
        "roles": { "payer": proposer, "payee": proposer },
        "adjudicator": "judge@dsp.fyi", "paymaster": "paymaster@dsp.fyi",
        "contribution": { "recipient": "fund@dsp.fyi", "fn": "max", "amount": amount, "percentage": percentage },
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
        "expires_at": probe
    });
    (format!("/agreements/{}/{proposer}/", agreement_id(&proposal)), proposal)
}

fn root_policy(sys: &SigningKey) -> serde_json::Value {
    let (dnssec_grant, dnssec_restriction) = dnssec_self_auth_policy_entries();
    let sys_pubkey = pubkey_str(sys);
    serde_json::json!({
        // `admin` is the sys KEY (never a name — a name could be IdP-issued).
        "roles": { "admin": [{ "key": sys_pubkey }] },
        "grants": [
            // Name claims: first-come create, owner-only update.
            { "to": "*", "can": ["create"], "on": "/sys/names/" },
            { "to": "owner", "can": ["update", "delete"], "on": "/sys/names/" },
            // Every signer owns its own top-level namespace: attestations live
            // at /<issuer>/attestations/<subject>/<type> (Attestation spec).
            { "to": "*", "can": ["post", "delete"], "on": "/$user/**" },
            // Provider listings: an identity may publish exactly its own entry,
            // at /providers/<kind>/<identity>/ (ID `listing`). Grant patterns
            // match an object's PATH, never path+id, so the identity is a path
            // segment (sbo-core policy/path.rs; bean browserid-pay-iovq: listing
            // layout fix, 2026-09-15).
            { "to": "*", "can": ["post"], "on": "/providers/paymasters/$user/**" },
            { "to": "*", "can": ["post"], "on": "/providers/adjudicators/$user/**" },
            // Agreements: append-only, one place per writer. Inside any
            // agreement an identity may CREATE only under its own place,
            // /agreements/<id>/<identity>/, so nobody can write into the place
            // another party's entry belongs in; nothing is ever updated. Which
            // places count for an agreement (the proposer's, the acceptor's,
            // the paymaster's, the adjudicator's) is decided by readers from
            // the proposal — the policy language cannot read another object's
            // payload (GENESIS.md).
            { "to": "*", "can": ["create"], "on": "/agreements/*/$user/**" },
            // Self-authorizing DNSSEC proof refresh (shared sbo fragment).
            dnssec_grant,
            // Governance: only the sys key may install/replace policy.
            { "to": { "role": "admin" }, "can": ["post", "transfer", "delete", "govern"], "on": "/**" }
        ],
        "restrictions": [
            { "on": "/providers/**", "require": { "schema": "provider.v1", "max_size": 16384 } },
            { "on": "/agreements/**", "require": { "max_size": 65536 } },
            // The ecosystem contribution floor. It applies to the object with
            // id `proposal` in a writer's place, /agreements/<id>/<writer>/;
            // the other objects that can sit there (acceptance, committed, settled, opened, ruling)
            // carry no contribution, so without the id this would reject all
            // of them. Requires the object-id + payload-
            // field policy features (sbo-pu34) — a daemon older than those
            // IGNORES both fields, silently not enforcing this, so never publish
            // this policy to a chain whose validators have not been upgraded.
            //
            // `fn` is pinned because without it a proposer picks `min` and pays
            // the smaller operand. Flooring both operands is conservative for a
            // floor on max() — stricter than strictly necessary, and sound. The
            // paymaster does the exact arithmetic at commit (it is given the
            // money part of the terms, which is sealed on chain in commitment
            // mode).
            {
                "on": "/agreements/*/*/",
                "id": "proposal",
                "require": { "fields": [
                    { "pointer": "/contribution/fn", "eq": "max" },
                    { "pointer": "/contribution/amount", "min": MIN_CONTRIBUTION_AMOUNT },
                    { "pointer": "/contribution/percentage", "min": MIN_CONTRIBUTION_PERCENTAGE }
                ]}
            },
            dnssec_restriction
        ]
    })
}


/// The `/sys/contribution` payload: what an agent SHOULD offer, plus the floor
/// the root policy actually enforces. Shared by genesis and `contribution-update`
/// so the two can never drift.
fn contribution_payload(recipient: &str, pct: f64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "recipient": recipient,
        "fn": "max",
        "suggested_amount": fmt_minor_str(MIN_CONTRIBUTION_AMOUNT_MINOR),
        "suggested_percentage": pct,
        "minimum": {
            "fn": "max",
            "amount": fmt_minor_str(MIN_CONTRIBUTION_AMOUNT_MINOR),
            "percentage": MIN_CONTRIBUTION_PERCENTAGE
        },
        "note": "The suggestion is what an agent should offer; `minimum` is the floor the root policy enforces on every proposal."
    }))
    .unwrap()
}

/// Build the genesis batch. The first two messages are the Mode A genesis
/// itself, in the order the Genesis Specification fixes; the daemon refuses
/// any other. The rest are ordinary writes by sys, admitted under the root
/// policy (admin holds `govern` on `/**`):
///   1. /sys/names/sys           (self-signed identity.v1 — Mode A)
///   2. /sys/policies/root
///   3. /sys/trust/brokers       (the attribution anchor), then the DNSSEC
///      anchors: /sys/trust/dnssec-bar and, with keys, /sys/trust/attester
///   4. /sys/contribution        (suggested ecosystem contribution)
fn build_genesis(sys: &SigningKey, broker: &str, attester_keys: &[sbo_core::browserid_core::PublicKey], recipient: &str, pct: f64) -> Result<Vec<u8>> {
    let mut batch = Vec::new();
    // 1. sys identity (self-signed). Reuse the core preset's exact shape by
    // taking the first message of the Mode A preset batch.
    let preset = sbo_core::presets::genesis(sys);
    let msgs = wire::parse_batch(&preset).expect("preset genesis parses");
    batch.extend(wire::serialize(&msgs[0]));
    // 2. root policy
    let policy = serde_json::to_vec(&root_policy(sys)).unwrap();
    batch.extend(signed_object(sys, "/sys/policies/", "root", "policy.v2", "application/json", policy, None, None, None));
    // 3. brokers and the DNSSEC anchors
    batch.extend(set_trust_brokers(sys, &[broker]));
    batch.extend(set_trust_dnssec_bar(sys, sbo_core::attribution::PROTOCOL_BAR, 0));
    if !attester_keys.is_empty() {
        batch.extend(set_trust_attester(sys, attester_keys, 0).map_err(|e| anyhow::anyhow!(e))?);
    }
    // 4. contribution suggestion
    let contribution = contribution_payload(recipient, pct);
    batch.extend(signed_object(sys, "/sys/", "contribution", "contribution.v1", "application/json", contribution, Some("sys"), None, None));
    Ok(batch)
}

fn repo_id(uri: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(uri.as_bytes())[..8])
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Commands::Keygen { out } => {
            let path = expand(&out);
            if path.exists() {
                bail!("{} exists — refusing to overwrite a sys key (regenesis with a new key is a deliberate step; move the old file aside first)", path.display());
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let key = SigningKey::generate();
            let body = serde_json::to_vec_pretty(&serde_json::json!({ "secret_key": hex::encode(key.to_bytes()) }))?;
            std::fs::write(&path, body)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            println!("✓ wrote sys key to {} (mode 600). pubkey {}", path.display(), pubkey_str(&key));
            println!("  BACK THIS FILE UP OUT OF BAND. Losing it means a regenesis (see deploy/GENESIS.md).");
        }
        Commands::Build { key_file, broker, contribution_recipient, contribution_percentage, attester_keys, out } => {
            let sys = load_key(&key_file)?;
            let attester_keys = attester_keys
                .iter()
                .map(|k| sbo_core::browserid_core::PublicKey::parse(k).map_err(|e| anyhow::anyhow!("--attester-key: {e}")))
                .collect::<Result<Vec<_>>>()?;
            if attester_keys.is_empty() {
                eprintln!("warning: no --attester-key; this genesis pins no attester");
            }
            let batch = build_genesis(&sys, &broker, &attester_keys, &contribution_recipient, contribution_percentage)?;
            std::fs::write(&out, &batch)?;
            let hash = sbo_core::genesis_hash_from_wire(&batch)?;
            let n = wire::parse_batch(&batch)?.len();
            println!("✓ wrote {out}: {} messages, {} bytes", n, batch.len());
            println!("  sys pubkey     {}", pubkey_str(&sys));
            println!("  genesis hash   {}", hash.to_string());
        }
        Commands::Submit { file } => {
            let data = std::fs::read(&file).with_context(|| format!("reading {file}"))?;
            let hash = sbo_core::genesis_hash_from_wire(&data).ok();
            println!("submitting {file} ({} bytes) to {} …", data.len(), turbo_endpoint());
            let id = turbo_submit(&data).await?;
            println!("✓ submission_id {id}");
            if let Some(h) = hash {
                println!("  batch hash     {}", h.to_string());
            }
            println!("  poll: dsp-genesis status {id}");
        }
        Commands::Status { submission_id } => {
            let v = turbo_status(&submission_id).await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Commands::Identity { file, block, chain, app_id, domain, node } => {
            let data = std::fs::read(&file).with_context(|| format!("reading {file}"))?;
            let hash = sbo_core::genesis_hash_from_wire(&data)?.to_string();
            let bare = format!("sbo+raw://{chain}:{app_id}/");
            let (ns, reference) = chain.split_once(':').context("chain must be namespace:reference")?;
            println!("canonical identity  {chain}:{app_id}:{block}:{hash}");
            println!("bare repo URI       {bare}");
            println!("pinned URI          sbo+raw://{chain}:{app_id}@{block}/?genesis={hash}");
            println!();
            println!("_sbo.{domain}.  IN  TXT  \"v=sbo1 repo=sbo+raw://{chain}:{app_id}@{block}/ genesis={hash} node={node}\"");
            println!();
            let entry = serde_json::json!([{
                "id": repo_id(&bare),
                "uri": { "chain": { "namespace": ns, "reference": reference }, "app_id": app_id, "first_block": block, "path": null,
                          "query": { "genesis": null, "as_of": null, "content_hash": null, "content_type": null, "content_schema": null, "encoding": null, "size": null, "extra": {} } },
                "display_uri": bare,
                "path": "/data/repos/dsp",
                "head": block - 1,
                "created_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs(),
                "expected_genesis": hash.to_string()
            }]);
            println!("daemon repos.json entry (append to the array):");
            println!("{}", serde_json::to_string(&entry[0])?);
        }
        Commands::PolicyLayer => {
            let layer = pay_policy_layer();
            println!("{}", serde_json::to_string_pretty(&layer)?);
            eprintln!();
            eprintln!("Merge these into the TARGET chain's existing root policy — do not replace it.");
            eprintln!("On app 506 that policy is mingo's, and it must be re-signed by MINGO's sys key:");
            eprintln!("  browserid-pay's sys key holds no `govern` there, so a write signed by it is refused.");
            eprintln!();
            eprintln!("Before publishing the contribution floor, check the deployed daemon enforces the");
            eprintln!("sbo-pu34 object-id + payload-field conditions. An older validator IGNORES both");
            eprintln!("fields silently: the policy installs, looks right, and enforces nothing.");
            eprintln!("Verify afterwards with `dsp-genesis policy-probe`, once the daemon has synced past");
            eprintln!("the block carrying the policy.");
        }
        Commands::PolicyUpdate { key_file, daemon, repo, dry_run, direct } => {
            // This REPLACES /sys/policies/root wholesale. That was right when
            // browserid-pay owned app 530; on a shared chain it would clobber
            // the host's policy. Refuse rather than rely on the daemon's
            // authorization check to save us (browserid-pay-4v59).
            if !repo.contains(":530/") {
                bail!(
                    "policy-update writes browserid-pay's WHOLE root policy to /sys/policies/root, \
                     replacing whatever is there. `{repo}` is not the chain browserid-pay owns. \
                     For a shared chain use `policy-layer` and merge the fragment into that chain's \
                     own root policy, signed by ITS admin key."
                );
            }
            let sys = load_key(&key_file)?;
            let policy = root_policy(&sys);
            let payload = serde_json::to_vec(&policy)?;
            let wire_bytes = signed_object(&sys, "/sys/policies/", "root", "policy.v2", "application/json", payload.clone(), Some("sys"), None, None);
            println!("{}", serde_json::to_string_pretty(&policy)?);
            println!("policy.v2 for /sys/policies/root: {} bytes payload, {} bytes wire, sys {}", payload.len(), wire_bytes.len(), pubkey_str(&sys));
            if dry_run {
                return Ok(());
            }
            let sub = if direct {
                let id = turbo_submit(&wire_bytes).await?;
                println!("✓ TurboDA submission_id {id}");
                id
            } else {
                let v = daemon_submit(&daemon, &repo, &wire_bytes).await?;
                println!("✓ daemon accepted: {}", serde_json::to_string(&v)?);
                v["submission_id"].as_str().unwrap_or("").to_string()
            };
            // Poll until the daemon serves the new payload (confirmed on chain).
            let want: serde_json::Value = serde_json::from_slice(&payload)?;
            let started = std::time::Instant::now();
            loop {
                if let Some(o) = daemon_get_object(&daemon, &repo, "/sys/policies/", "root").await? {
                    let got = o.get("payload").or_else(|| o.get("content")).or_else(|| o.get("value")).cloned();
                    let got = match got {
                        Some(serde_json::Value::String(s)) => serde_json::from_str::<serde_json::Value>(&s).ok().or_else(|| {
                            base64::engine::general_purpose::URL_SAFE_NO_PAD
                                .decode(&s)
                                .ok()
                                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                        }),
                        other => other,
                    };
                    if got.as_ref() == Some(&want) {
                        let block = o.get("block").cloned().unwrap_or(serde_json::Value::Null);
                        // The daemon serves an accepted write from its overlay
                        // before the DA batch lands; wait for the confirmed copy.
                        if o.get("confirmed").and_then(|c| c.as_bool()) == Some(false) {
                            println!("  … accepted (overlay, block {block}); waiting for on-chain confirmation");
                        } else {
                            println!("✓ /sys/policies/root now serves the new policy (confirmed, block {block}; submission {sub})");
                            break;
                        }
                    }
                }
                if started.elapsed() > std::time::Duration::from_secs(900) {
                    bail!("timed out waiting for the daemon to serve the new policy (submission {sub})");
                }
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            }
        }
        Commands::ContributionUpdate { key_file, daemon, repo, recipient, percentage, dry_run } => {
            let sys = load_key(&key_file)?;
            let payload = contribution_payload(&recipient, percentage);
            println!("{}", String::from_utf8_lossy(&payload));
            if dry_run {
                return Ok(());
            }
            let wire = signed_object(&sys, "/sys/", "contribution", "contribution.v1", "application/json", payload, Some("sys"), None, None);
            let v = daemon_submit(&daemon, &repo, &wire).await?;
            println!("✓ daemon accepted: {}", serde_json::to_string(&v)?);
        }
        Commands::PolicyProbe { key_file, daemon, repo, identity, percentage, amount, expect_accept, squat } => {
            let key = load_key(&key_file)?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
            if squat {
                // Someone else's place inside an agreement: the grant covers
                // only the writer's own, so this must be refused whatever the
                // payload says. The contribution is compliant, so the floor is
                // not what refuses it.
                let (_, proposal) = probe_proposal(&identity, "1.00", 1.0, now);
                let path = format!("/agreements/{}/nobody@example.com/", agreement_id(&proposal));
                let wire = signed_object(
                    &key, &path, "proposal",
                    "agreement.proposal.v1", "application/json", serde_json::to_vec(&proposal)?, Some(&identity), None, None,
                );
                println!("probing a write by {identity} under someone else's place, {path}");
                match daemon_submit(&daemon, &repo, &wire).await {
                    Err(e) => println!("✓ refused, as it should be:\n  {e}"),
                    Ok(v) => {
                        println!("✗ ACCEPTED — a writer can create outside its own place: {}", serde_json::to_string(&v)?);
                        println!("  a junk object now exists at {path}proposal");
                        std::process::exit(1);
                    }
                }
                return Ok(());
            }
            let (path, proposal) = probe_proposal(&identity, &amount, percentage, now);
            let wire = signed_object(
                &key, &path, "proposal",
                "agreement.proposal.v1", "application/json", serde_json::to_vec(&proposal)?, Some(&identity), None, None,
            );
            println!("probing with contribution amount {amount}, percentage {percentage} (floor is 0.01 / 0.01)");
            println!("  writing as {identity} at {path}");
            match (daemon_submit(&daemon, &repo, &wire).await, expect_accept) {
                (Err(e), false) => {
                    println!("✓ refused, as it should be:\n  {e}");
                    println!("  (read the reason: a refusal because {identity} may not write at its own place is not the floor working — rerun with --expect-accept to tell them apart)");
                }
                (Ok(_), true) => println!("✓ accepted, as it should be — a compliant proposal still writes"),
                (Ok(v), false) => {
                    println!("✗ ACCEPTED — the contribution floor is NOT being enforced: {}", serde_json::to_string(&v)?);
                    println!("  a junk proposal now exists at {path}proposal");
                    std::process::exit(1);
                }
                (Err(e), true) => {
                    println!("✗ REFUSED — a COMPLIANT proposal at the proposer's own place does not write:\n  {e}");
                    std::process::exit(1);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The batch this tool builds is a genesis the daemon accepts: the Mode A
    /// prefix (sys identity, then the root policy) in the order the Genesis
    /// Specification fixes. Found broken by a local-chain rehearsal: the
    /// policy used to come last, which the strict validator refuses.
    #[test]
    fn the_built_batch_is_a_valid_mode_a_genesis() {
        let sys = SigningKey::generate();
        let batch = build_genesis(&sys, "browserid.me", &[], "fund@example.com", 0.5).unwrap();
        let messages = wire::parse_batch(&batch).unwrap();
        let info = sbo_core::Genesis::validate_at(&messages, None, &sbo_core::attribution::TrustAnchors::default())
            .expect("a valid genesis");
        assert_eq!(info.prefix_len, 2);
        assert_eq!(info.sys_key, sys.public_key());
        let paths: Vec<String> = messages.iter().map(|m| format!("{}{}", m.path, m.id.as_str())).collect();
        assert_eq!(&paths[..2], ["/sys/names/sys", "/sys/policies/root"]);
        assert!(paths.contains(&"/sys/trust/brokers".to_string()));
        assert!(paths.contains(&"/sys/trust/dnssec-bar".to_string()));
        // Past the prefix the ordinary rules apply: a write with no Owner is
        // unattributed and dropped (this lost /sys/contribution once).
        for m in &messages[info.prefix_len..] {
            assert_eq!(m.owner.as_ref().map(|o| o.as_str()), Some("sys"), "{}{}", m.path, m.id.as_str());
        }
    }

    /// Both places the policy is defined say the same thing about agreements:
    /// a writer creates only under its own place, and the contribution floor
    /// sits on the proposal there.
    #[test]
    fn agreements_are_one_place_per_writer_in_both_policies() {
        use sbo_core::message::Path as SboPath;
        use sbo_core::policy::{PathPattern, PolicyVars};
        let sys = SigningKey::generate();
        for policy in [pay_policy_layer(), root_policy(&sys)] {
            let on_agreements = |list: &str| -> Vec<serde_json::Value> {
                policy[list].as_array().unwrap().iter()
                    .filter(|e| e["on"].as_str().is_some_and(|p| p.starts_with("/agreements/")))
                    .cloned().collect()
            };
            assert_eq!(on_agreements("grants"), vec![serde_json::json!(
                { "to": "*", "can": ["create"], "on": "/agreements/*/$user/**" }
            )]);
            assert_eq!(on_agreements("restrictions"), vec![
                serde_json::json!({ "on": "/agreements/**", "require": { "max_size": 65536 } }),
                serde_json::json!({ "on": "/agreements/*/*/", "id": "proposal", "require": { "fields": [
                    { "pointer": "/contribution/fn", "eq": "max" },
                    { "pointer": "/contribution/amount", "min": 0.01 },
                    { "pointer": "/contribution/percentage", "min": 0.01 }
                ]}}),
            ]);
        }

        // What those patterns mean to the matcher the daemon uses.
        let alice = PolicyVars { user: Some("alice@x.test"), ..Default::default() };
        let at = |pattern: &str, path: &str| PathPattern::new(pattern).matches(&SboPath::parse(path).unwrap(), &alice);
        let grant = "/agreements/*/$user/**";
        assert!(at(grant, "/agreements/agr_x/alice@x.test/"));
        assert!(at(grant, "/agreements/agr_x/alice@x.test/evidence/"));
        assert!(!at(grant, "/agreements/agr_x/bob@y.test/"), "not under someone else's place");
        assert!(!at(grant, "/agreements/agr_x/"), "not in the agreement's own container");
        let floor = "/agreements/*/*/";
        assert!(at(floor, "/agreements/agr_x/alice@x.test/"));
        assert!(!at(floor, "/agreements/agr_x/alice@x.test/evidence/"));
        assert!(!at(floor, "/agreements/agr_x/"));
    }

    /// The probe writes at the proposer's own place, under the id its payload
    /// hashes to, with no `id` in the payload.
    #[test]
    fn the_probe_proposal_sits_at_the_proposers_place_under_its_own_hash() {
        let (path, proposal) = probe_proposal("sys", "0.00", 0.0, 1_765_000_000);
        let id = agreement_id(&proposal);
        assert_eq!(path, format!("/agreements/{id}/sys/"));
        assert!(proposal.get("id").is_none());
        assert_eq!(proposal["parties"]["proposer"], "sys");
        // The paymaster is named by identity, and nothing asks for a rating.
        assert_eq!(proposal["paymaster"], "paymaster@dsp.fyi");
        assert!(proposal.get("min_reputation").is_none());
        // The contribution carries the three fields the floor looks at.
        assert_eq!(proposal["contribution"], serde_json::json!({ "recipient": "fund@dsp.fyi", "fn": "max", "amount": "0.00", "percentage": 0.0 }));
        assert_eq!(id.len(), 47);
        assert!(id.starts_with("agr_"));
        // Worked out independently:
        // printf '{"a":1,"b":"x"}' | openssl dgst -sha256 -binary | basenc --base64url
        assert_eq!(agreement_id(&serde_json::json!({ "b": "x", "a": 1.0 })), "agr_7PnpjsBkHiMRP_POi9x40N3SSYhlF_1Kf2jMg9TmVmc");
        // Another run is another proposal, so another id.
        assert_ne!(path, probe_proposal("sys", "0.00", 0.0, 1_765_000_001).0);
    }
}
