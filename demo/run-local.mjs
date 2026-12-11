#!/usr/bin/env node
// Local end-to-end demo / test for browserid-pay.
//
// Starts: a stub daemon and the reference manager (in-process), demo-idp, the
// paymaster (PAY_DEV), the judge (JUDGE_DEV, canned ruling) and the indexer.
// Two people, alice and bob, each give the manager a grant at the paymaster
// and have an agent connected there. Then:
//   contract 1: propose → accept → commit → handoff → receipt → deliver →
//               acknowledge → the paymaster settles
//   contract 2: … → deliver → dispute → material → opened → response →
//               ruling (split 30/20) → the paymaster settles as ruled
//   contract 3: the limits. One commit allowed under the manager's
//               minimum-reputation limit, one refused by it, and one refused
//               by the paymaster's ceiling.
// Every step asserts what the record and the paymaster show; any failure
// exits non-zero. Run with `make demo-local` (cargo binaries are built first).
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
import { DeviceAgent } from "@browserid-ng/agent";
import { Agreements, DaemonChain, writerPath, evidencePath, agreementId } from "@browserid-ng/agreements";
import { StubDaemon } from "./lib/daemon.mjs";
import { DemoAgent, verifyVia } from "./lib/agent.mjs";
import { ReferenceManager } from "./lib/manager.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const TARGET = process.env.CARGO_TARGET_DIR || join(homedir(), ".cache", "cargo-target");
const BIN = (name) => join(TARGET, "debug", name);
const PORTS = { idp: 3900, pay: 3300, judge: 3400, index: 3500, manager: 3600 };
const REPO = "sbo+raw://avail:turing:506/";
// People (accounts at the paymaster) and their agents (the parties on the record).
const ALICE = "alice@x.test", BOB = "bob@y.test", JUDGE = "judge@dsp.test", ESCROW = "paymaster@dsp.test", FUND = "fund@dsp.test", MANAGER = "manager@dsp.test";
const ALICE_AGENT = "alice+agent@x.test", BOB_AGENT = "bob+agent@y.test";
const RESPONSE_WINDOW_SECS = 300;

const children = [];
const tmp = mkdtempSync(join(tmpdir(), "browserid-pay-demo-"));
const log = (...a) => console.log("▸", ...a);
const step = (s) => console.log(`\n== ${s}`);

function run(name, bin, env) {
  const child = spawn(bin, [], { env: { ...process.env, ...env, RUST_LOG: process.env.RUST_LOG || "warn" }, stdio: ["ignore", "pipe", "pipe"] });
  child.stdout.on("data", (d) => process.env.DEMO_VERBOSE && process.stdout.write(`[${name}] ${d}`));
  child.stderr.on("data", (d) => process.env.DEMO_VERBOSE && process.stderr.write(`[${name}] ${d}`));
  child.on("exit", (code) => { if (code !== null && code !== 0 && !shuttingDown) console.error(`[${name}] exited with ${code}`); });
  children.push(child);
  return child;
}
let shuttingDown = false;
const onShutdown = [];
function shutdown() { shuttingDown = true; for (const c of children) c.kill("SIGTERM"); for (const f of onShutdown) f(); }

async function waitFor(what, fn, { tries = 100, ms = 100 } = {}) {
  for (let i = 0; i < tries; i++) {
    try { const v = await fn(); if (v) return v; } catch {}
    await new Promise((r) => setTimeout(r, ms));
  }
  throw new Error(`timeout waiting for ${what}`);
}
const getJson = (url) => fetch(url).then((r) => (r.ok ? r.json() : null));
const postJson = async (url, body, headers = {}) => {
  const r = await fetch(url, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(`${url} → ${r.status}: ${JSON.stringify(j)}`);
  return j;
};

/** The stub daemon speaks the real read + submit routes; no override needed. */
const LocalChain = DaemonChain;

async function main() {
  // ---- infrastructure -------------------------------------------------------
  step("start the stub daemon, demo-idp, paymaster, judge, indexer and the reference manager");
  const daemon = new StubDaemon();
  const daemonOrigin = await daemon.listen();
  const payOrigin = `http://127.0.0.1:${PORTS.pay}`;
  const judgeOrigin = `http://127.0.0.1:${PORTS.judge}`;
  const managerOrigin = `http://127.0.0.1:${PORTS.manager}`;
  const chain = new LocalChain({ daemon: daemonOrigin, repo: REPO });
  daemon.put("/sys/", "contribution", { recipient: FUND, suggested_percentage: 1.0 }, "sys", "contribution.v1");

  run("idp", BIN("demo-idp"), { DEMO_IDP_PORT: String(PORTS.idp) });
  const idp = await waitFor("demo-idp", () => getJson(`http://127.0.0.1:${PORTS.idp}/demo/issuer`));
  const trust = `${idp.domain}=${idp.public_key}`;
  log(`demo-idp ${idp.origin} (issuer ${idp.domain})`);
  const admin = { authorization: "Bearer demo" };

  // The paymaster's record identity: what an approval at the broker would have
  // produced. It writes `committed` and `settled` under it.
  const ec = await postJson(`${idp.origin}/demo/credential`, { identity: ESCROW });
  const escrowChainGrant = await postJson(`${idp.origin}/demo/grant`, {
    grantor: ESCROW, grantee: ESCROW, audience: REPO, holder: ec.holder,
    scopes: ["action:post", "path:/agreements/**", "path:/providers/paymasters/**", `path:/${ESCROW}/**`],
  });
  const payDir = join(tmp, "pay");
  mkdirSync(payDir, { recursive: true });
  writeFileSync(join(payDir, "paymaster-credential.json"), JSON.stringify({
    credential: { device_key: ec.device_key, agent_device_cert: ec.agent_device_cert, idp: ec.idp, identity: ESCROW },
    grants: [{ audience: REPO, warrant: escrowChainGrant.warrant, config_cert: escrowChainGrant.config_cert }],
  }));

  run("pay", BIN("paymaster"), {
    PAY_DATA_DIR: payDir,
    PAY_DEV: "1", PAY_PORT: String(PORTS.pay), PAY_ORIGIN: payOrigin, PAY_TRUST_ISSUER: trust, PAY_ACCEPTED_FALLBACKS: idp.domain,
    ADMIN_TOKEN: "demo", DATABASE_PATH: join(tmp, "paymaster.db"), BROKER: idp.origin, PAY_SESSION_SECRET: "demo",
    // The paymaster READS the record: it checks a commit against the proposal
    // and acceptance there, and settles from the entries it finds when told to
    // look. Without this it would read production while the demo writes to the stub.
    DAEMON: daemonOrigin, REPO,
    // Who may show the account setup page in a frame: the manager.
    PAYMASTER_FRAME_ANCESTORS: managerOrigin,
  });
  await waitFor("paymaster", () => fetch(`${payOrigin}/healthz`).then((r) => r.ok));
  // The paymaster is found by identity: its listing on the record, and the
  // same document at its own origin. If it has not posted the listing itself,
  // the document it serves is put on the record under its identity.
  const payDoc = await waitFor("the paymaster's well-known document", () => getJson(`${payOrigin}/.well-known/paymaster`));
  assert.deepEqual([payDoc.identity, payDoc.origin], [ESCROW, payOrigin], "the paymaster's document names its identity and origin");
  assert.equal(payDoc.conformance, "browserid-pay-paymaster-v2");
  daemon.put(`/providers/paymasters/${ESCROW}/`, "listing", payDoc, ESCROW, "provider.v1");
  const payListing = daemon.get(`/providers/paymasters/${ESCROW}/`, "listing").value;
  assert.deepEqual([payListing.identity, payListing.origin], [ESCROW, payOrigin], "listing and document agree");
  log(`paymaster ${payOrigin} listed as ${ESCROW}, fee ${payListing.fee.amount}`);
  // The contribution fund is an account the operator runs: it can be paid.
  await postJson(`${payOrigin}/admin/account`, { account: FUND, can_be_paid: true }, admin);

  // The judge's identity: what an approval at the broker would have produced.
  // Two grants, both its own: one to write to the record, one to sign in to
  // the paymaster as itself, which is how it sets up the account its fee is
  // paid into (it has no manager).
  const jc = await postJson(`${idp.origin}/demo/credential`, { identity: JUDGE });
  const grantFor = (audience, scopes) => postJson(`${idp.origin}/demo/grant`, { grantor: JUDGE, grantee: JUDGE, audience, scopes, holder: jc.holder });
  const chainGrant = await grantFor(REPO, ["action:post", "path:/agreements/**", "path:/providers/adjudicators/**", `path:/${JUDGE}/**`]);
  const payGrant = await grantFor(payOrigin, ["login"]);
  const judgeCredential = { device_key: jc.device_key, agent_device_cert: jc.agent_device_cert, idp: jc.idp, identity: JUDGE };
  const judgeDir = join(tmp, "judge");
  mkdirSync(judgeDir, { recursive: true });
  writeFileSync(join(judgeDir, "judge-credential.json"), JSON.stringify({
    credential: judgeCredential,
    grants: [{ audience: REPO, warrant: chainGrant.warrant, config_cert: chainGrant.config_cert }, { audience: payOrigin, warrant: payGrant.warrant, config_cert: payGrant.config_cert }],
  }));
  run("judge", BIN("judge"), {
    JUDGE_DEV: "1", JUDGE_PORT: String(PORTS.judge), JUDGE_ORIGIN: judgeOrigin, JUDGE_DATA_DIR: judgeDir, JUDGE_TRUST_ISSUER: trust,
    JUDGE_ACCEPTED_FALLBACKS: idp.domain, SBO_DAEMON: daemonOrigin, JUDGE_CHAIN_AUDIENCE: REPO, JUDGE_PAYMASTERS: payOrigin,
    JUDGE_SUBMIT_URL: `${daemonOrigin}/v1/submit`, BROKER: idp.origin, JUDGE_RESPONSE_WINDOW_SECS: String(RESPONSE_WINDOW_SECS),
    JUDGE_FAKE_RULING: JSON.stringify({ outcome: "split", split: { payee: "30.00", payer: "20.00" }, fee: "escrow", reasoning: "Half the summaries were delivered; the rest were not. Price split accordingly." }),
  });
  await waitFor("judge", () => fetch(`${judgeOrigin}/healthz`).then((r) => r.ok));
  const listing = await waitFor("judge provider listing on the record", () => daemon.get(`/providers/adjudicators/${JUDGE}/`, "listing"));
  assert.equal(listing.creator, JUDGE, "listing is attributed to the judge");
  assert.ok(listing.value.sealing_key, "listing carries the sealing key");
  assert.equal(listing.value.response_window_secs, RESPONSE_WINDOW_SECS);
  assert.equal(listing.value.conformance, "browserid-pay-adjudicator-v2");
  const judgeDoc = await getJson(`${judgeOrigin}/.well-known/adjudicator`);
  assert.deepEqual([judgeDoc.identity, judgeDoc.origin, judgeDoc.sealing_key], [JUDGE, judgeOrigin, listing.value.sealing_key], "the judge's document agrees with its listing");
  // At startup the judge signs in to the paymaster as itself and sets its
  // account up to be paid. Wait for that: a commit is refused until it has.
  const judgeAtPay = new DeviceAgent(judgeCredential);
  judgeAtPay.addGrant(payGrant.pair);
  await waitFor("the judge's account at the paymaster", async () => {
    const st = await postJson(`${payOrigin}/api/accounts/status`, { presentation: await judgeAtPay.assertionFor(payOrigin) });
    return st.can_be_paid === true;
  }, { tries: 150, ms: 200 });
  log(`judge ${judgeOrigin} listed as ${JUDGE}, sealing key ${listing.value.sealing_key.slice(0, 12)}…, can be paid at the paymaster`);

  // The indexer: polls the stub daemon every second; its scorecard is asserted at the end.
  const indexOrigin = `http://127.0.0.1:${PORTS.index}`;
  run("index", BIN("indexer"), { INDEX_PORT: String(PORTS.index), INDEX_ORIGIN: indexOrigin, DAEMON: daemonOrigin, REPO, POLL_SECS: "1", DATABASE_PATH: join(tmp, "indexer.db"), INDEX_DATA_DIR: tmp });
  await waitFor("indexer", () => fetch(`${indexOrigin}/healthz`).then((r) => r.ok));

  // The reference manager: a stand-in for the real one, with its own identity.
  const manager = await ReferenceManager.create({ idp: idp.origin, identity: MANAGER, chain, verify: verifyVia(idp.origin) });
  await manager.listen(PORTS.manager);
  assert.equal(manager.origin, managerOrigin);
  onShutdown.push(() => manager.close());
  log(`manager ${managerOrigin} as ${MANAGER} (reference stand-in)`);

  // ---- people, accounts, agents ---------------------------------------------------
  step("two people set up: a grant to the manager, an account at the paymaster, an agent with limits");
  const mk = async (email) => {
    const agent = await DemoAgent.create(idp.origin, email);
    const sdk = new Agreements({ agent: agent.agent, chain, repo: REPO, manager: managerOrigin, obtainWarrants: agent.obtainAll, broker: idp.origin, index: indexOrigin });
    return { agent, sdk };
  };
  const alice = await mk(ALICE), bob = await mk(BOB);
  // 1. The person approves ONE grant on the manager's first screen: the
  //    manager may set the account up, and commit up to a ceiling.
  const CEILING = { alice: { amount: "200.00", currency: "USD", window: "P30D" }, bob: { amount: "100.00", currency: "USD", window: "P30D" } };
  assert.equal(manager.connectPerson(ALICE, await alice.agent.grantToManager(manager, payOrigin, CEILING.alice)), payOrigin);
  manager.connectPerson(BOB, await bob.agent.grantToManager(manager, payOrigin, CEILING.bob));
  // 2. The manager asks for the one-time setup link and the person ticks the
  //    two boxes on the paymaster's page: pay, and be paid.
  const setup = await manager.setUpAccount(ALICE, payOrigin, { pay: true, payout: true });
  assert.match(setup.setup_url, new RegExp(`^${payOrigin}/setup\\?t=`));
  assert.equal(setup.expires_in, 600);
  assert.match(setup.frame_policy || "", new RegExp(`frame-ancestors[^;]*${managerOrigin}`), "only the manager may frame the setup page");
  assert.notEqual((await fetch(setup.setup_url)).status, 200, "the setup link works once");
  await manager.setUpAccount(BOB, payOrigin, { pay: true, payout: true });
  const acct0 = await manager.accountStatus(ALICE, payOrigin);
  assert.deepEqual([acct0.can_pay, acct0.can_be_paid], [true, true], "alice can pay and be paid");
  assert.deepEqual([acct0.ceiling.amount, acct0.ceiling.currency, acct0.ceiling.window], [CEILING.alice.amount, "USD", "P30D"], "the ceiling is the one in her grant");
  assert.equal(Number(acct0.ceiling.used), 0);
  const used = async () => Number((await manager.accountStatus(ALICE, payOrigin)).ceiling.used);
  // 3. The person connects an agent. No limits yet.
  manager.connectAgent(ALICE_AGENT, ALICE);
  manager.connectAgent(BOB_AGENT, BOB);
  // Money behind an account is operator test credit at this stage.
  const credit = (identity, amount) => postJson(`${payOrigin}/admin/credit`, { identity, amount, memo: "demo" }, admin);
  await credit(ALICE, "100.00");
  await credit(BOB, "10.00");
  const stateOf = (id) => getJson(`${payOrigin}/api/agreements/${id}`);
  // Balances via the account page's session: sign in as the person.
  const balance = async (who) => {
    const p = await who.agent.humanPresentationFor(payOrigin);
    const r = await fetch(`${payOrigin}/api/login`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ presentation: p }) });
    assert.ok(r.ok, `login as ${who.agent.human}: ${r.status}`);
    const cookie = r.headers.get("set-cookie").split(";")[0];
    const me = await fetch(`${payOrigin}/api/me`, { headers: { cookie } }).then((x) => x.json());
    if (process.env.DEMO_DUMP_ME) console.log(`ME ${who.agent.human} ${JSON.stringify(me)}`);
    return me;
  };
  assert.equal((await balance(alice)).balance, "100.00");
  assert.equal((await balance(bob)).balance, "10.00");
  log(`alice 100.00 (ceiling ${CEILING.alice.amount} a month), bob 10.00; both can pay and be paid`);
  // An entry the paymaster or the judge owes: wait for it on the record,
  // telling the service to look again while it is not there.
  const entry = (who, id, oid, sdk) => waitFor(`${oid} by ${who} for ${id}`, async () => {
    const o = daemon.get(writerPath(id, who), oid);
    if (!o) await sdk.look(id);
    return o;
  }, { tries: 100, ms: 200 });

  const TERMS = {
    title: "Summarize 10 papers",
    description: "Bob's agent summarizes ten papers alice's agent names; delivery is a commitment over the summaries sent off-chain.",
    obligations: [
      // Deadlines are times on the record's clock. Left unset so the SDK
      // bounds them from the record's current time.
      { by: ALICE_AGENT, what: "hand over the ten papers", kind: "input" },
      { by: BOB_AGENT, what: "deliver ten summaries", kind: "deliverable", depends_on: 0 },
    ],
    price: { amount: "50.00", currency: "USD" },
    evidence: "a delivery commitment over the summaries",
  };

  // ---- contract 1: settled by acknowledgement ---------------------------------------
  step("contract 1 — propose, accept, commit, deliver, acknowledge");
  const p1 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  log(`proposed ${p1.id}: fees ${p1.terms.fees.paymaster} + ${p1.terms.fees.adjudicator}, 1% contribution`);
  assert.deepEqual(alice.agent.cards.map((c) => c.map((g) => g.audience)), [[REPO]], "alice was asked once, for the grant to write to the record, and for nothing at the paymaster");
  assert.equal(p1.proposal.paymaster, ESCROW, "the proposal names the paymaster by identity");
  const prop1 = daemon.get(writerPath(p1.id, ALICE_AGENT), "proposal");
  assert.equal(prop1.creator, ALICE_AGENT, "written by the agent, at the agent's own place");
  assert.equal(prop1.grantor, ALICE, "under the person's grant: the record says whose agent this is");
  assert.equal(p1.id, agreementId(p1.proposal), "the id is the proposal's hash");

  await bob.sdk.accept(p1.id, p1.terms);
  const acc1 = daemon.get(writerPath(p1.id, BOB_AGENT), "acceptance");
  assert.deepEqual([acc1.creator, acc1.grantor], [BOB_AGENT, BOB]);
  assert.equal((await bob.sdk.status(p1.id)).stage, "binding");
  log("accepted (binding)");

  // The agent asks its manager; the manager asks the paymaster under alice's grant.
  assert.deepEqual(await alice.sdk.commit(p1.id), { state: "committed" });
  const com1 = await entry(ESCROW, p1.id, "committed", alice.sdk);
  assert.equal(com1.creator, ESCROW);
  assert.deepEqual(com1.value, { v: 1, id: p1.id }, "no amount on the record");
  assert.equal((await alice.sdk.status(p1.id)).stage, "active");
  assert.equal((await stateOf(p1.id)).state, "committed");
  assert.equal((await balance(alice)).balance, "44.00", "100 − (50 + 0.50 + 5.00 + 0.50) committed");
  assert.equal(await used(), 56, "56.00 of the ceiling used");
  assert.deepEqual(await alice.sdk.commit(p1.id), { state: "committed" }, "asking again returns the first result");
  assert.equal((await balance(alice)).balance, "44.00", "and charges nothing");
  log("committed: alice 44.00 (56.00 held by the paymaster)");

  // Evidence patterns (docs/specs/evidence-patterns.md): alice hands off the
  // papers (commitment + manifest), bob acknowledges receipt, THEN delivers.
  assert.deepEqual((await bob.sdk.obligations(p1.id)).map((o) => o.state), ["pending", "blocked"], "bob is blocked until the papers are handed off");
  const papers = Array.from({ length: 10 }, (_, i) => `paper ${i + 1}`);
  const h1 = await alice.sdk.handoff(p1.id, { content: papers, obligation: 0, note: "the ten papers" });
  assert.equal(daemon.get(evidencePath(p1.id, ALICE_AGENT), h1.evidence_id).value.kind, "handoff");
  assert.equal(h1.evidence.manifest.count, 10);
  const r1 = await bob.sdk.acknowledgeReceipt(p1.id, { handoff_id: h1.evidence_id, content: papers });
  assert.equal(r1.evidence.ok, true);
  assert.equal(daemon.get(evidencePath(p1.id, BOB_AGENT), r1.evidence_id).value.handoff, h1.evidence_id);
  assert.deepEqual((await bob.sdk.obligations(p1.id)).map((o) => o.state), ["met", "pending"], "receipt met the input; the deliverable is pending");
  log("handoff + receipt on the record (input obligation met)");
  const d1 = await bob.sdk.deliver(p1.id, { content: { summaries: ["…x10"] }, note: "all ten" });
  assert.match(d1.evidence.commitment, /^sha256:/);
  // Alice acknowledges: an entry on the record, then a look at the paymaster.
  const s1 = await alice.sdk.settle(p1.id, { note: "great" });
  assert.equal(s1.evidence.kind, "acknowledgement");
  const set1 = await entry(ESCROW, p1.id, "settled", bob.sdk);
  assert.deepEqual(set1.value, { v: 1, id: p1.id, outcome: "acknowledged" });
  assert.deepEqual(await stateOf(p1.id), { id: p1.id, state: "settled", outcome: "acknowledged" });
  assert.equal((await balance(bob)).balance, "60.00", "bob got the price");
  assert.equal((await balance(alice)).balance, "49.00", "alice got the unused adjudicator fee back");
  const st1 = await alice.sdk.status(p1.id);
  assert.deepEqual([st1.stage, st1.outcome], ["settled", "acknowledged"]);
  log(`settled: bob 60.00, alice 49.00 (adjudicator fee returned); paymaster fee 0.50, contribution 0.50 to ${FUND}`);

  // ---- contract 2: settled by ruling ------------------------------------------------
  step("contract 2 — propose, accept, commit, deliver, dispute, response, ruling");
  await credit(ALICE, "100.00");
  const p2 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  await bob.sdk.accept(p2.id, p2.terms);
  await alice.sdk.commit(p2.id);
  await entry(ESCROW, p2.id, "committed", alice.sdk);
  assert.equal((await balance(alice)).balance, "93.00", "149 − 56");
  const d2 = await bob.sdk.deliver(p2.id, { content: { summaries: ["…x5"] }, note: "five of ten" });
  const asked = alice.agent.asked.length;
  // Alice disputes: the entry, the terms sealed to the judge, a look at the paymaster.
  const disp = await alice.sdk.dispute(p2.id, { note: "only half delivered" });
  assert.equal(alice.agent.asked.length, asked, "a dispute asks the person for nothing, and signs in nowhere");
  assert.deepEqual(disp.material.matched, ["terms"], "the judge matched the terms to the proposal's commitment");
  const opened = await entry(JUDGE, p2.id, "opened", alice.sdk);
  assert.equal(opened.creator, JUDGE);
  assert.deepEqual(opened.value, { v: 1, id: p2.id, window_secs: RESPONSE_WINDOW_SECS });
  assert.equal((await stateOf(p2.id)).state, "disputed");
  log(`disputed ${p2.id}: the paymaster keeps holding, the judge opened the case at ${opened.time} on the record's clock`);

  // Bob reads the dispute off the record and answers by opening his delivery.
  const stB = await bob.sdk.status(p2.id);
  assert.equal(stB.stage, "disputed");
  assert.equal(stB.dispute.respond_by, opened.time + RESPONSE_WINDOW_SECS, "the deadline is the opened entry's time plus its window");
  assert.equal(stB.dispute.you_must_respond, true, "status tells bob he must respond");
  assert.equal((await bob.sdk.nextStep()).action, "respond");
  assert.equal(daemon.get(writerPath(p2.id, JUDGE), "ruling"), null, "no ruling before bob's response");
  const resp = await bob.sdk.respond(p2.id, { note: "here are the five I delivered", reveal: true });
  assert.deepEqual(resp.evidence, { v: 1, id: p2.id, kind: "response", by: BOB_AGENT, note: "here are the five I delivered" });
  assert.equal(daemon.get(evidencePath(p2.id, BOB_AGENT), resp.evidence_id).value.kind, "response", "response on the record");
  assert.deepEqual(resp.material.map((m) => [m.evidence_id, m.matched]), [[d2.evidence_id, [d2.evidence_id]]], "the judge matched the opened delivery to its commitment");
  log(`bob responded and opened ${d2.evidence_id}: matched`);

  const rulingObj = await entry(JUDGE, p2.id, "ruling", bob.sdk);
  assert.equal(rulingObj.creator, JUDGE, "ruling on the record, written by the judge");
  assert.equal(rulingObj.value.outcome, "split");
  assert.ok(Array.isArray(rulingObj.value.considered?.opened) && rulingObj.value.considered.through > 0, "the ruling says what the judge looked at");
  // The judge told the paymaster to look; the paymaster settles from the ruling.
  const set2 = await entry(ESCROW, p2.id, "settled", bob.sdk);
  assert.deepEqual(set2.value, { v: 1, id: p2.id, outcome: "ruled" });
  assert.deepEqual(await stateOf(p2.id), { id: p2.id, state: "settled", outcome: "ruled" });
  assert.equal(daemon.get(`/u/${JUDGE}/attestations/${ALICE_AGENT}/`, "agreement:ruled")?.creator, JUDGE, "attestation on the agent that was a party");
  assert.equal((await balance(bob)).balance, "90.00", "bob: 60 + 30 (payee share)");
  assert.equal((await balance(alice)).balance, "113.00", "alice: 93 + 20 (payer share); adjudicator fee spent");
  const st2 = await alice.sdk.status(p2.id);
  assert.deepEqual([st2.stage, st2.outcome], ["settled", "ruled"]);
  log(`ruled split 30/20: bob 90.00, alice 113.00, judge paid 5.00`);

  // ---- reputation ----------------------------------------------------------------
  step("reputation — the indexer's signed scorecard for bob");
  // The indexer polls the daemon every second, and contract 2 already counts
  // once it is disputed: wait until its poll has also seen the ruling.
  const rep = await waitFor("bob's scorecard counting both agreements, the ruling included", async () => {
    const c = await getJson(`${indexOrigin}/v1/reputation?subject=${encodeURIComponent(BOB_AGENT)}`);
    return c.counts?.counted === 2 && c.inputs?.agreements?.some((i) => i.outcome?.startsWith("ruled")) ? c : null;
  }, { tries: 60, ms: 500 });
  assert.equal(rep.formula, "browserid-pay-reputation-v1");
  assert.equal(rep.grantor, BOB, "the person behind bob's agent, read from the record");
  assert.equal(rep.n_counterparty_accounts, 1, "alice's account is the only counterparty account");
  assert.ok(rep.score > 0 && rep.score <= 100, `score ${rep.score}`);
  const ruled = rep.inputs.agreements.find((i) => i.outcome?.startsWith("ruled"));
  assert.ok(ruled, "the ruled agreement is an input");
  assert.equal(ruled.role, "payee");
  assert.ok(Math.abs(ruled.share - 0.6) < 1e-6, `bob's share of the split is 0.6, got ${ruled.share}`);
  assert.equal(ruled.responded, true, "bob answered the dispute");
  // The signature verifies against the published key (a JWS over the canonical card).
  const { PublicKey } = await import("@browserid-ng/agent");
  const key = await getJson(`${indexOrigin}/v1/reputation/key`);
  const [h, pl, sig] = rep.signature.split(".");
  const unsigned = { ...rep }; delete unsigned.signature;
  const canonical = (v) => Array.isArray(v) ? `[${v.map(canonical).join(",")}]` : v && typeof v === "object" ? `{${Object.keys(v).sort().map((k) => `${JSON.stringify(k)}:${canonical(v[k])}`).join(",")}}` : JSON.stringify(v);
  assert.equal(Buffer.from(pl, "base64url").toString("utf8"), canonical(unsigned), "JWS payload is the canonical card");
  assert.ok(PublicKey.parse(key.public_key).verify(Buffer.from(`${h}.${pl}`), sig), "signature verifies");
  // Aggregated to the person: same two agreements.
  const acct = await getJson(`${indexOrigin}/v1/reputation?subject=${encodeURIComponent(BOB)}`);
  assert.equal(acct.counts.counted, 2, "the person's card pools their agent's agreements");
  log(`bob's scorecard: score ${rep.score} (completion ${rep.components.completion.toFixed(2)}, dispute_record ${rep.components.dispute_record.toFixed(2)}, responsiveness ${rep.components.responsiveness.toFixed(2)}, promptness ${rep.components.promptness.toFixed(2)}, tenure ${rep.components.tenure.toFixed(2)}), ${rep.n_counterparty_accounts} counterparty account, signed by ${key.public_key.slice(0, 12)}…`);

  // ---- contract 3: the limits ---------------------------------------------------------
  step("contract 3 — the manager's limit on the agent, and the paymaster's ceiling on the manager");
  // Alice tells the manager: my agent may deal only with agents rated at
  // least N at this indexer. That is the manager's own data; the paymaster
  // never hears of it.
  const threshold = Math.max(1, Math.floor(rep.score) - 5);
  manager.connectAgent(ALICE_AGENT, ALICE, { min_reputation: { indexer: indexOrigin, score: threshold } });
  const p3 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  assert.equal(p3.proposal.min_reputation, undefined, "the limit is not in the proposal");
  await bob.sdk.accept(p3.id, p3.terms);
  assert.deepEqual(await alice.sdk.commit(p3.id), { state: "committed" });
  await entry(ESCROW, p3.id, "committed", alice.sdk);
  assert.equal((await balance(alice)).balance, "57.00", "113 − 56");
  log(`committed ${p3.id} under "only agents rated ≥ ${threshold}": bob is rated ${rep.score}`);

  // A limit bob does not meet: the manager refuses and the paymaster is never asked.
  manager.connectAgent(ALICE_AGENT, ALICE, { min_reputation: { indexer: indexOrigin, score: 99 } });
  const p4 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  await bob.sdk.accept(p4.id, p4.terms);
  await assert.rejects(alice.sdk.commit(p4.id), (e) => e.code === "reputation_below_minimum", "the manager refuses: bob is rated below 99");
  assert.equal(await stateOf(p4.id), null, "the paymaster has never heard of the agreement");
  log(`refused ${p4.id} by the manager under "rated ≥ 99": reputation_below_minimum`);

  // With that limit lifted the manager passes it on, and the paymaster refuses:
  // three commits have used 168.00 of alice's 200.00 ceiling, and 56.00 more does not fit.
  manager.connectAgent(ALICE_AGENT, ALICE);
  assert.equal(await used(), 168);
  await assert.rejects(alice.sdk.commit(p4.id), (e) => e.code === "over_ceiling", "the paymaster refuses: over the ceiling in alice's grant");
  assert.equal(daemon.get(writerPath(p4.id, ESCROW), "committed"), null, "nothing was committed");
  assert.equal((await balance(alice)).balance, "57.00", "and nothing was charged");
  log(`refused ${p4.id} by the paymaster: over_ceiling (168.00 of 200.00 used)`);

  console.log("\nOK — settled by acknowledgement; settled by ruling; and the limits: one commit allowed under the manager's reputation limit, one refused by it, one refused by the paymaster's ceiling.");
}

main()
  .then(() => { shutdown(); rmSync(tmp, { recursive: true, force: true }); process.exit(0); })
  .catch((e) => { console.error("\nFAILED:", e); shutdown(); process.exit(1); });
