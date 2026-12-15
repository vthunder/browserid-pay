#!/usr/bin/env node
// Local end-to-end demo / test for browserid-pay.
//
// Starts: a stub daemon and the reference manager (in-process), demo-idp, the
// paymaster (PAY_DEV), the judge (JUDGE_DEV, canned ruling), the indexer and
// the relay (RELAY_DEV).
// Two people, alice and bob, each approve one card for the manager: a grant
// at the paymaster (which the manager keeps), and grants at the record and
// the relay that it may pass on (`manage:agents`). The manager registers each
// person's agent at the person's registry (demo-idp) and hands it its managed
// grants; from then on the agents act on chains of seven objects. Then:
// agreement.v2: the buyer pays when the work is done. Approval charges
// nothing; the paymaster charges on acceptance (or silence, or a ruling).
//   contract 1: propose → accept → approve → handoff → receipt → deliver →
//               request changes → deliver again → accept the delivery →
//               the paymaster charges alice and pays bob (`paid`)
//   contract 2: … → deliver → dispute (the clock stops) → material → opened
//               → response → ruling (split 30/20) → the paymaster charges
//               the ruled share
//   contract 3: the limits. One approval allowed under the manager's
//               minimum-reputation limit, one refused by it, and one refused
//               by the paymaster's ceiling.
//   contract 4: cutting off. Bob revokes his agent at his registry; its next
//               write is refused, and a fresh record from the manager does
//               not bring it back.
// Every step asserts what the record and the paymaster show; any failure
// exits non-zero. Run with `make demo-local` (cargo binaries are built first).
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
import { DeviceAgent } from "@browserid-ng/agent";
import { Agreements, DaemonChain, writerPath, evidencePath, agreementId, presentationRecords, CHAIN_SCOPES, sealingKeyId } from "@browserid-ng/agreements";
import { StubDaemon } from "./lib/daemon.mjs";
import { DemoAgent, verifyVia } from "./lib/agent.mjs";
import { ReferenceManager } from "./lib/manager.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const TARGET = process.env.CARGO_TARGET_DIR || join(homedir(), ".cache", "cargo-target");
const BIN = (name) => join(TARGET, "debug", name);
const PORTS = { idp: 3900, pay: 3300, judge: 3400, index: 3500, manager: 3600, relay: 3700 };
const REPO = "sbo+raw://avail:turing:506/";
// People (accounts at the paymaster) and their agents (the parties on the record).
const ALICE = "alice@x.test", BOB = "bob@y.test", JUDGE = "judge@dsp.test", PAYMASTER = "paymaster@dsp.test", FUND = "fund@dsp.test", MANAGER = "manager@dsp.test";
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
  step("start the stub daemon, demo-idp, paymaster, judge, indexer, relay and the reference manager");
  const daemon = new StubDaemon({ repo: REPO });
  const daemonOrigin = await daemon.listen();
  const payOrigin = `http://127.0.0.1:${PORTS.pay}`;
  const judgeOrigin = `http://127.0.0.1:${PORTS.judge}`;
  const managerOrigin = `http://127.0.0.1:${PORTS.manager}`;
  const relayOrigin = `http://127.0.0.1:${PORTS.relay}`;
  const chain = new LocalChain({ daemon: daemonOrigin, repo: REPO });
  daemon.put("/sys/", "contribution", { recipient: FUND, suggested_percentage: 1.0 }, "sys", "contribution.v1");

  run("idp", BIN("demo-idp"), { DEMO_IDP_PORT: String(PORTS.idp) });
  const idp = await waitFor("demo-idp", () => getJson(`http://127.0.0.1:${PORTS.idp}/demo/issuer`));
  const trust = `${idp.domain}=${idp.public_key}`;
  log(`demo-idp ${idp.origin} (issuer ${idp.domain})`);
  // From here on the record checks what it is shown: every write's
  // presentation must verify for the repo, revocation bits included.
  daemon.verify = verifyVia(idp.origin);
  const admin = { authorization: "Bearer demo" };

  // The paymaster's record identity: what an approval at the broker would have
  // produced. It writes `approved` and `paid` under it.
  const ec = await postJson(`${idp.origin}/demo/credential`, { identity: PAYMASTER });
  const escrowChainGrant = await postJson(`${idp.origin}/demo/grant`, {
    grantor: PAYMASTER, grantee: PAYMASTER, audience: REPO, holder: ec.holder,
    scopes: ["action:post", "path:/agreements/**", "path:/providers/paymasters/**", `path:/${PAYMASTER}/**`],
  });
  const payDir = join(tmp, "pay");
  mkdirSync(payDir, { recursive: true });
  writeFileSync(join(payDir, "paymaster-credential.json"), JSON.stringify({
    credential: { device_key: ec.device_key, agent_device_cert: ec.agent_device_cert, idp: ec.idp, identity: PAYMASTER },
    grants: [{ audience: REPO, warrant: escrowChainGrant.warrant, config_cert: escrowChainGrant.config_cert }],
  }));

  run("pay", BIN("paymaster"), {
    PAY_DATA_DIR: payDir,
    PAY_DEV: "1", PAY_PORT: String(PORTS.pay), PAY_ORIGIN: payOrigin, PAY_TRUST_ISSUER: trust, PAY_ACCEPTED_FALLBACKS: idp.domain,
    ADMIN_TOKEN: "demo", DATABASE_PATH: join(tmp, "paymaster.db"), BROKER: idp.origin, PAY_SESSION_SECRET: "demo",
    // The paymaster READS the record: it checks an approval against the
    // proposal and acceptance there, and charges from the entries it finds
    // when told to look. Without this it would read production while the demo
    // writes to the stub.
    DAEMON: daemonOrigin, REPO,
  });
  await waitFor("paymaster", () => fetch(`${payOrigin}/healthz`).then((r) => r.ok));
  // The paymaster is found by identity: its listing on the record, and the
  // same document at its own origin. If it has not posted the listing itself,
  // the document it serves is put on the record under its identity.
  const payDoc = await waitFor("the paymaster's well-known document", () => getJson(`${payOrigin}/.well-known/paymaster`));
  assert.deepEqual([payDoc.identity, payDoc.origin], [PAYMASTER, payOrigin], "the paymaster's document names its identity and origin");
  assert.equal(payDoc.conformance, "browserid-pay-paymaster-v3");
  assert.ok(payDoc.deal_limit?.base && payDoc.card_fee, "the listing carries the deal limit and the card fee");
  assert.ok(payDoc.sealing_key && payDoc.sealing_scheme === "sealed-mlkem768-v1", "the paymaster publishes the key rulings are sealed to");
  daemon.put(`/providers/paymasters/${PAYMASTER}/`, "listing", payDoc, PAYMASTER, "provider.v1");
  const payListing = daemon.get(`/providers/paymasters/${PAYMASTER}/`, "listing").value;
  assert.deepEqual([payListing.identity, payListing.origin], [PAYMASTER, payOrigin], "listing and document agree");
  log(`paymaster ${payOrigin} listed as ${PAYMASTER}, fee ${payListing.fee.amount}`);
  // The contribution fund is an account like any other: made on first use,
  // and every account can be paid.

  // The judge's identity: what an approval at the broker would have produced.
  // Two grants, both its own: one to write to the record, one to sign in to
  // the paymaster as itself (it has no manager). Its account, which its fee
  // is paid into, is made on first use.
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
    JUDGE_FAKE_RULING: JSON.stringify({ outcome: "split", split: { payee: "30.00", payer: "20.00" }, fee: "payer", reasoning: "Half the summaries were delivered; the rest were not. Price split accordingly." }),
  });
  await waitFor("judge", () => fetch(`${judgeOrigin}/healthz`).then((r) => r.ok));
  const listing = await waitFor("judge provider listing on the record", () => daemon.get(`/providers/adjudicators/${JUDGE}/`, "listing"));
  assert.equal(listing.creator, JUDGE, "listing is attributed to the judge");
  assert.ok(listing.value.sealing_key, "listing carries the sealing key");
  assert.equal(listing.value.response_window_secs, RESPONSE_WINDOW_SECS);
  assert.equal(listing.value.conformance, "browserid-pay-adjudicator-v2");
  const judgeDoc = await getJson(`${judgeOrigin}/.well-known/adjudicator`);
  assert.deepEqual([judgeDoc.identity, judgeDoc.origin, judgeDoc.sealing_key], [JUDGE, judgeOrigin, listing.value.sealing_key], "the judge's document agrees with its listing");
  // The judge can read its own account at the paymaster, signed in as itself.
  const judgeAtPay = new DeviceAgent(judgeCredential);
  judgeAtPay.addGrant(payGrant.pair);
  const judgeAccount = await postJson(`${payOrigin}/api/accounts/status`, { presentation: await judgeAtPay.assertionFor(payOrigin) });
  assert.equal(judgeAccount.ceiling, null, "no ceiling: the judge pays for nothing");
  log(`judge ${judgeOrigin} listed as ${JUDGE}, sealing key ${listing.value.sealing_key.slice(0, 12)}…`);

  // The indexer: polls the stub daemon every second; its scorecard is asserted at the end.
  const indexOrigin = `http://127.0.0.1:${PORTS.index}`;
  run("index", BIN("indexer"), { INDEX_PORT: String(PORTS.index), INDEX_ORIGIN: indexOrigin, DAEMON: daemonOrigin, REPO, POLL_SECS: "1", DATABASE_PATH: join(tmp, "indexer.db"), INDEX_DATA_DIR: tmp });
  await waitFor("indexer", () => fetch(`${indexOrigin}/healthz`).then((r) => r.ok));

  // The relay: agents message each other by identity. The demo IdP is also
  // the registry that signs agent registrations, under its host name (no
  // port), so that name is pinned to the same key.
  run("relay", BIN("relay"), {
    RELAY_DEV: "1", RELAY_PORT: String(PORTS.relay), RELAY_ORIGIN: relayOrigin, DATABASE_PATH: join(tmp, "relay.db"),
    RELAY_TRUST_ISSUER: `${trust},${new URL(idp.origin).hostname}=${idp.public_key}`, RELAY_ACCEPTED_FALLBACKS: idp.domain,
  });
  await waitFor("relay", () => fetch(`${relayOrigin}/healthz`).then((r) => r.ok));

  // The reference manager: a stand-in for the real one, with its own identity.
  const manager = await ReferenceManager.create({ idp: idp.origin, identity: MANAGER, chain, verify: verifyVia(idp.origin) });
  await manager.listen(PORTS.manager);
  assert.equal(manager.origin, managerOrigin);
  onShutdown.push(() => manager.close());
  log(`manager ${managerOrigin} as ${MANAGER} (reference stand-in)`);

  // ---- people, accounts, agents ---------------------------------------------------
  step("two people set up: grants to the manager, test credit at the paymaster, a managed agent with limits");
  const mk = async (email) => {
    const agent = await DemoAgent.create(idp.origin, email);
    const sdk = new Agreements({
      agent: agent.agent, chain, repo: REPO, manager: managerOrigin, obtainWarrants: agent.obtainAll, broker: idp.origin, index: indexOrigin,
      // An agent record lasts a day: a fresh one comes from the manager.
      renewGrant: (audience) => agent.managedGrants(managerOrigin, audience),
    });
    return { agent, sdk };
  };
  const alice = await mk(ALICE), bob = await mk(BOB);
  // 1. The person approves ONE card on the manager's first screen. At the
  //    paymaster: the manager may have deals approved and charged up to a
  //    ceiling (`pay:charge`), read the account (`pay:read`) and add test
  //    credit (`pay:fund`). At the record and the relay: it may connect
  //    agents (`manage:agents`) and pass these scopes on to them.
  const CEILING = { alice: { amount: "150.00", currency: "USD", window: "P1M" }, bob: { amount: "100.00", currency: "USD", window: "P1M" } };
  const passOn = (agent) => ({ [REPO]: CHAIN_SCOPES(agent), [relayOrigin]: ["message"] });
  const aliceGrants = await alice.agent.grantToManager(manager, payOrigin, CEILING.alice, passOn(ALICE_AGENT));
  const bobGrants = await bob.agent.grantToManager(manager, payOrigin, CEILING.bob, passOn(BOB_AGENT));
  assert.equal(manager.connectPerson(ALICE, aliceGrants.pay), payOrigin);
  manager.connectPerson(BOB, bobGrants.pay);
  assert.deepEqual(aliceGrants.manage.map((g) => manager.connectManagerGrant(g)), [{ grantor: ALICE, audience: REPO }, { grantor: ALICE, audience: relayOrigin }]);
  for (const g of bobGrants.manage) manager.connectManagerGrant(g);
  // 2. No account setup: accounts are made on first use. The manager adds
  //    test credit under the person's grant (`pay:fund`).
  assert.equal((await manager.fund(ALICE, payOrigin, "100.00")).balance, "100.00");
  assert.equal((await manager.fund(BOB, payOrigin, "10.00")).balance, "10.00");
  const acct0 = await manager.accountStatus(ALICE, payOrigin);
  assert.equal(acct0.can_pay, true, "alice can pay: her account has been funded");
  assert.deepEqual(acct0.needs, [], "nothing needs her");
  assert.deepEqual([acct0.ceiling.amount, acct0.ceiling.currency, acct0.ceiling.window], [CEILING.alice.amount, "USD", "P1M"], "the ceiling is the one in her grant");
  assert.equal(Number(acct0.ceiling.used), 0);
  const used = async () => Number((await manager.accountStatus(ALICE, payOrigin)).ceiling.used);
  // 3. The person connects an agent. No limits yet. The manager registers it
  //    at the person's registry (signed with its authentication cert key),
  //    and the agent collects its managed grants: an agent record per
  //    audience, signed by the manager, with the registration, the person's
  //    grant to the manager and both config certs.
  manager.connectAgent(ALICE_AGENT, ALICE);
  manager.connectAgent(BOB_AGENT, BOB);
  for (const who of [alice, bob]) {
    await manager.registerAgent(who.agent.email, who.agent.agent.holder);
    assert.deepEqual(await who.agent.managedGrants(managerOrigin), [REPO, relayOrigin]);
  }
  const onChain = presentationRecords(await alice.agent.agent.assertionFor(REPO));
  assert.equal((await alice.agent.agent.assertionFor(REPO)).split("~").length, 7, "the agent presents seven objects");
  assert.deepEqual([onChain.record.grantee, onChain.record.manager, onChain.root.grantor, onChain.root.grantee], [ALICE_AGENT, MANAGER, ALICE, MANAGER]);
  assert.deepEqual(onChain.record.scopes, CHAIN_SCOPES(ALICE_AGENT), "the agent record passes on the record scopes, without manage:agents");
  const chained = await verifyVia(idp.origin)(await alice.agent.agent.assertionFor(REPO), REPO);
  assert.deepEqual([chained.ok, chained.email, chained.grantee, chained.manager], [true, ALICE, ALICE_AGENT, MANAGER], "verified: the person is the grantor, the agent acts, the manager is named");
  // The manager cannot hand an agent more than the person granted it.
  assert.throws(() => manager.records.signRecord({ audience: REPO, agentIdentity: ALICE_AGENT, holder: alice.agent.agent.holder, scopes: ["action:post", "path:/**"], registration: manager.agents.get(ALICE_AGENT).registrations.get(REPO) }), /not in the manager grant/);
  log(`agents registered at ${idp.origin} and holding managed grants for the record and the relay`);
  // Money behind an account is operator test credit at this stage: a later
  // top-up goes through the admin route (`/api/accounts/fund` allows one a minute).
  const credit = (identity, amount) => postJson(`${payOrigin}/admin/credit`, { identity, amount, memo: "demo" }, admin);
  const stateOf = (id) => getJson(`${payOrigin}/api/agreements/${id}`);
  // Balances under the person's grant (`pay:read`), read by the manager.
  const balance = async (who) => (await manager.accountStatus(who.agent.human, payOrigin)).balance;
  log(`alice 100.00 (ceiling ${CEILING.alice.amount} a month), bob 10.00`);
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
    // Obligations carry no deadlines: the schedule is the deal's timing
    // (default: 6 h to deliver, 6 h to review, 2 rounds of changes).
    obligations: [
      { by: ALICE_AGENT, what: "hand over the ten papers", kind: "input" },
      { by: BOB_AGENT, what: "deliver ten summaries", kind: "deliverable", depends_on: 0 },
    ],
    price: { amount: "50.00", currency: "USD" },
    evidence: "a delivery commitment over the summaries",
  };

  // ---- contract 1: paid on acceptance ------------------------------------------------
  step("contract 1 — propose, accept, approve, deliver, request changes, deliver again, accept");
  const p1 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  log(`proposed ${p1.id}: fees ${p1.terms.fees.paymaster} + ${p1.terms.fees.adjudicator}, 1% contribution, paid on completion`);
  assert.deepEqual(alice.agent.cards.map((c) => c.map((g) => g.audience)), [[payOrigin, REPO, relayOrigin]], "alice was asked once, on the manager's first screen; her agent asked her for nothing");
  assert.equal(p1.proposal.paymaster, PAYMASTER, "the proposal names the paymaster by identity");
  assert.deepEqual([p1.proposal.v, p1.proposal.payment, p1.proposal.schedule], [2, "on_completion", { deliver_secs: 21600, review_secs: 21600, max_revisions: 2 }], "the clear payment and schedule, with the defaults");
  const prop1 = daemon.get(writerPath(p1.id, ALICE_AGENT), "proposal");
  assert.equal(prop1.creator, ALICE_AGENT, "written by the agent, at the agent's own place");
  assert.equal(prop1.grantor, ALICE, "the person at the root of the agent's chain: the record says whose agent this is, and it is not the manager's");
  assert.equal(p1.id, agreementId(p1.proposal), "the id is the proposal's hash");

  // The terms travel off the record, through the relay: each agent is
  // admitted there on its chain, as itself.
  const relay = async (who, route, body) => postJson(`${relayOrigin}${route}`, { presentation: await who.agent.agent.assertionFor(relayOrigin), ...body });
  await relay(alice, "/api/send", { to: BOB_AGENT, body: JSON.stringify({ id: p1.id, terms: p1.terms }) });
  const inbox = await relay(bob, "/api/receive", { since: 0 });
  assert.equal(inbox.me, BOB_AGENT, "the mailbox is the agent's own");
  assert.deepEqual(inbox.messages.map((m) => m.from), [ALICE_AGENT], "from the agent, not its person or its manager");
  const sent = JSON.parse(inbox.messages[0].body);
  assert.equal(sent.id, p1.id);

  await bob.sdk.accept(p1.id, sent.terms);
  const acc1 = daemon.get(writerPath(p1.id, BOB_AGENT), "acceptance");
  assert.deepEqual([acc1.creator, acc1.grantor], [BOB_AGENT, BOB]);
  assert.equal((await bob.sdk.status(p1.id)).stage, "binding");
  log("accepted (binding)");

  // The agent asks its manager; the manager asks the paymaster under alice's
  // grant. Approval charges nothing: alice pays when the work is done.
  assert.deepEqual(await alice.sdk.approve(p1.id), { state: "approved", held: false });
  const app1 = await entry(PAYMASTER, p1.id, "approved", alice.sdk);
  assert.equal(app1.creator, PAYMASTER);
  assert.deepEqual(app1.value, { v: 2, id: p1.id, held: false }, "no amount on the record");
  const st1a = await alice.sdk.status(p1.id);
  assert.deepEqual([st1a.stage, st1a.payment_state, st1a.next_deadline_is], ["approved", "approved", "delivery"]);
  assert.equal(st1a.next_deadline, app1.time + 21600, "bob delivers within deliver_secs of the approved entry");
  assert.equal(st1a.waiting_on, BOB_AGENT, "bob's turn");
  assert.equal((await stateOf(p1.id)).state, "approved");
  assert.equal(await balance(alice), "100.00", "nothing charged at approval");
  assert.ok((await used()) > 0, "the approved deal counts against the ceiling");
  assert.deepEqual(await alice.sdk.approve(p1.id), { state: "approved", held: false }, "asking again returns the first result");
  log(`approved at ${app1.time} on the record's clock: alice still 100.00; bob delivers by ${st1a.next_deadline}`);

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
  const d1 = await bob.sdk.deliver(p1.id, { content: { summaries: ["…x9"] }, note: "nine of ten" });
  assert.match(d1.evidence.commitment, /^sha256:/);
  const st1d = await alice.sdk.status(p1.id);
  assert.deepEqual([st1d.stage, st1d.next_deadline_is, st1d.waiting_on], ["delivered", "review", ALICE_AGENT], "alice's turn: she has review_secs to accept, ask for changes or dispute");
  // Alice asks for changes: sealed to the parties; bob gets a fresh deliver_secs.
  const ch1 = await alice.sdk.requestChanges(p1.id, "paper 7 is missing");
  assert.equal(daemon.get(evidencePath(p1.id, ALICE_AGENT), ch1.evidence_id).value.kind, "changes");
  assert.ok(!JSON.stringify(daemon.get(evidencePath(p1.id, ALICE_AGENT), ch1.evidence_id)).includes("paper 7"), "the note is not on the record in the clear");
  const st1c = await bob.sdk.status(p1.id);
  assert.deepEqual([st1c.stage, st1c.clock.round, st1c.clock.revisions_left, st1c.waiting_on], ["changes", 1, 1, BOB_AGENT], "round 1: bob delivers again");
  await bob.sdk.deliver(p1.id, { content: { summaries: ["…x10"] }, note: "all ten" });
  // Alice accepts the delivery: an entry on the record, then a look at the paymaster.
  const s1 = await alice.sdk.acceptDelivery(p1.id, { note: "great" });
  assert.equal(s1.evidence.kind, "acknowledgement");
  assert.equal(s1.evidence.ok, true);
  const paid1 = await entry(PAYMASTER, p1.id, "paid", bob.sdk);
  assert.deepEqual(paid1.value, { v: 2, id: p1.id, accepted: "acknowledged", late: false, value_band: "10-100", currency: "USD" });
  assert.equal((await stateOf(p1.id)).state, "paid");
  assert.equal(await balance(bob), "60.00", "bob got the price (no card fee on test credit)");
  assert.equal(await balance(alice), "49.00", "alice paid 50 + 0.50 + 0.50; no ruling, so no adjudicator fee");
  const st1 = await alice.sdk.status(p1.id);
  assert.deepEqual([st1.stage, st1.done, st1.payment_state], ["paid", true, "paid"]);
  log(`paid on acceptance: bob 60.00, alice 49.00; paymaster fee 0.50, contribution 0.50 to ${FUND}`);

  // ---- contract 2: charged as ruled ------------------------------------------------
  step("contract 2 — propose, accept, approve, deliver, dispute, response, ruling");
  await credit(ALICE, "100.00");
  const p2 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  await bob.sdk.accept(p2.id, p2.terms);
  await alice.sdk.approve(p2.id);
  await entry(PAYMASTER, p2.id, "approved", alice.sdk);
  assert.equal(await balance(alice), "149.00", "nothing charged at approval");
  const d2 = await bob.sdk.deliver(p2.id, { content: { summaries: ["…x5"] }, note: "five of ten" });
  const asked = alice.agent.asked.length;
  // Alice disputes inside her review window: the entry, the terms sealed to
  // the judge, a look at the paymaster. The clock stops: nobody is charged
  // until the ruling.
  const disp = await alice.sdk.dispute(p2.id, { note: "only half delivered" });
  assert.equal(alice.agent.asked.length, asked, "a dispute asks the person for nothing, and signs in nowhere");
  assert.deepEqual(disp.material.matched, ["terms"], "the judge matched the terms to the proposal's commitment");
  const opened = await entry(JUDGE, p2.id, "opened", alice.sdk);
  assert.equal(opened.creator, JUDGE);
  assert.deepEqual(opened.value, { v: 1, id: p2.id, window_secs: RESPONSE_WINDOW_SECS });
  assert.equal((await stateOf(p2.id)).state, "disputed");
  assert.equal((await alice.sdk.status(p2.id)).clock.state, "disputed", "the dispute stopped the clock");
  log(`disputed ${p2.id}: the clock stopped, the judge opened the case at ${opened.time} on the record's clock`);

  // Bob reads the dispute off the record and answers by opening his delivery.
  const stB = await bob.sdk.status(p2.id);
  assert.equal(stB.stage, "disputed");
  assert.equal(stB.dispute.respond_by, opened.time + RESPONSE_WINDOW_SECS, "the deadline is the opened entry's time plus its window");
  assert.equal(stB.dispute.you_must_respond, true, "status tells bob he must respond");
  // `nextStep` finds bob's agreements through the indexer, which reads the
  // record once a second: wait until it has seen this one.
  await waitFor("the indexer listing contract 2", async () => (await bob.sdk.mine()).includes(p2.id));
  assert.equal((await bob.sdk.nextStep()).action, "respond");
  assert.equal(daemon.get(writerPath(p2.id, JUDGE), "ruling"), null, "no ruling before bob's response");
  const resp = await bob.sdk.respond(p2.id, { note: "here are the five I delivered", reveal: true });
  assert.equal(resp.evidence.note_sealed?.scheme, "sealed-mlkem768-v1", "bob's note is sealed to the parties");
  assert.ok(!JSON.stringify(daemon.get(evidencePath(p2.id, BOB_AGENT), resp.evidence_id)).includes("five I delivered"), "the record does not carry it");
  assert.equal((await alice.sdk.status(p2.id)).dispute.answer, "here are the five I delivered", "alice reads it");
  assert.equal(daemon.get(evidencePath(p2.id, BOB_AGENT), resp.evidence_id).value.kind, "response", "response on the record");
  assert.deepEqual(resp.material.map((m) => [m.evidence_id, m.matched]), [[d2.evidence_id, [d2.evidence_id]]], "the judge matched the opened delivery to its commitment");
  log(`bob responded and opened ${d2.evidence_id}: matched`);

  const rulingObj = await entry(JUDGE, p2.id, "ruling", bob.sdk);
  assert.equal(rulingObj.creator, JUDGE, "ruling on the record, written by the judge");
  assert.equal(rulingObj.value.outcome, "split");
  assert.ok(Array.isArray(rulingObj.value.considered?.opened) && rulingObj.value.considered.through > 0, "the ruling says what the judge looked at");
  // In public the ruling says the price was divided, not how or why: the
  // reasons and the amounts are sealed to the two parties and the paymaster.
  assert.deepEqual(Object.keys(rulingObj.value).sort(), ["considered", "id", "outcome", "sealed", "v"]);
  assert.equal(rulingObj.value.v, 2);
  assert.equal(rulingObj.value.sealed.paymaster_key, sealingKeyId(payListing.sealing_key), "the ruling names the paymaster key it sealed to");
  for (const secret of ["Half the summaries", "30.00", "20.00"]) assert.ok(!JSON.stringify(rulingObj.value).includes(secret), `${secret} is not on the record in the clear`);
  for (const party of [alice, bob]) {
    const r = (await party.sdk.status(p2.id)).ruling;
    assert.deepEqual([r.unsealed, r.outcome, r.split, r.fee], [true, "split", { payee: "30.00", payer: "20.00" }, "payer"], "each party opens the ruling with the terms it holds");
    assert.match(r.reasoning, /^Half the summaries were delivered/);
  }
  const onlooker = new Agreements({ agent: { email: "carol@example.com" }, chain, repo: REPO, index: indexOrigin });
  const seen = (await onlooker.status(p2.id)).ruling;
  assert.deepEqual(seen, { v: 2, id: p2.id, outcome: "split", considered: rulingObj.value.considered, commitment: rulingObj.value.sealed.commitment, unsealed: false, why: "not_a_party" }, "a non-party reads only the public part");
  // The judge told the paymaster to look; the paymaster charges the ruled share.
  const paid2 = await entry(PAYMASTER, p2.id, "paid", bob.sdk);
  assert.deepEqual(paid2.value, { v: 2, id: p2.id, accepted: "ruled", late: false, value_band: "10-100", currency: "USD" });
  assert.equal((await stateOf(p2.id)).state, "paid");
  assert.equal(daemon.get(`/u/${JUDGE}/attestations/${ALICE_AGENT}/`, "agreement:ruled")?.creator, JUDGE, "attestation on the agent that was a party");
  assert.equal(await balance(bob), "90.00", "bob: 60 + 30 (the ruled share of the price)");
  assert.equal(await balance(alice), "113.20", "alice: 149 − (30 + 0.50 fee + 0.30 contribution on 30 + 5.00 adjudicator fee, hers by the ruling)");
  const st2 = await alice.sdk.status(p2.id);
  assert.deepEqual([st2.stage, st2.done, st2.outcome], ["paid", true, "ruled"]);
  // Nothing public says how the price was divided: not the judge's
  // attestations, and not the indexer's row once it has read the ruling.
  for (const who of [ALICE_AGENT, BOB_AGENT]) {
    const att = daemon.get(`/u/${JUDGE}/attestations/${who}/`, "agreement:ruled").value.value;
    assert.deepEqual(Object.keys(att).sort(), ["contract", "disputed_by", "outcome", "responded", "reveals_matched", "role"]);
  }
  const row = await waitFor("the indexer's row for the ruled agreement", async () => {
    const a = await getJson(`${indexOrigin}/v1/agreements/${p2.id}`);
    return a.results?.ruling ? a : null;
  }, { tries: 60, ms: 500 });
  assert.deepEqual(row.results.ruling, { v: 2, id: p2.id, outcome: "split", considered: rulingObj.value.considered }, "the indexer serves who won and nothing sealed");
  for (const secret of ["Half the summaries", "30.00", "20.00"]) assert.ok(!JSON.stringify(row).includes(secret), `the indexer does not serve ${secret}`);
  log(`ruled split 30/20, sealed: bob 90.00, alice 113.20, judge paid 5.00; the record and the indexer say only "split"`);

  // ---- reputation ----------------------------------------------------------------
  step("reputation — the indexer's signed scorecard for bob");
  // The indexer polls the daemon every second, and contract 2 already counts
  // once it is disputed: wait until its poll has also seen the ruling.
  const rep = await waitFor("bob's scorecard counting both agreements, the ruling included", async () => {
    const c = await getJson(`${indexOrigin}/v1/reputation?subject=${encodeURIComponent(BOB_AGENT)}`);
    return c.counts?.counted === 2 && c.inputs?.agreements?.some((i) => i.outcome?.startsWith("ruled")) ? c : null;
  }, { tries: 60, ms: 500 });
  assert.equal(rep.formula, "browserid-pay-reputation-v3");
  assert.equal(rep.grantor, BOB, "the person behind bob's agent, read from the record");
  assert.equal(rep.n_counterparty_accounts, 1, "alice's account is the only counterparty account");
  assert.ok(rep.score > 0 && rep.score <= 100, `score ${rep.score}`);
  const ruled = rep.inputs.agreements.find((i) => i.outcome?.startsWith("ruled"));
  assert.ok(ruled, "the ruled agreement is an input");
  assert.equal(ruled.role, "payee");
  assert.deepEqual([ruled.outcome, ruled.share], ["ruled:split", null], "how the split divided the price is sealed, so it counts neither for bob nor against him");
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
  log(`bob's scorecard: score ${rep.score} (completion ${rep.components.completion.toFixed(2)}, dispute_record ${rep.components.dispute_record.toFixed(2)}, responsiveness ${rep.components.responsiveness.toFixed(2)}, tenure ${rep.components.tenure.toFixed(2)}), ${rep.n_counterparty_accounts} counterparty account, signed by ${key.public_key.slice(0, 12)}…`);

  // ---- contract 3: the limits ---------------------------------------------------------
  step("contract 3 — the manager's limit on the agent, and the paymaster's ceiling on the manager");
  // Alice tells the manager: my agent may deal only with agents rated at
  // least N at this indexer. That is the manager's own data; the paymaster
  // never hears of it.
  // And: a deal priced over 40.00 is put to her first.
  const threshold = Math.max(1, Math.floor(rep.score) - 5);
  manager.connectAgent(ALICE_AGENT, ALICE, { min_reputation: { indexer: indexOrigin, score: threshold }, single_deal: "40.00" });
  const p3 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  assert.equal(p3.proposal.min_reputation, undefined, "the limit is not in the proposal");
  // Before accepting, the agent may ask its manager whether the deal is within its limits.
  const preflight = await alice.sdk.check({ counterparty: BOB_AGENT, paymaster: PAYMASTER, price: TERMS.price, fees: p3.terms.fees });
  assert.equal(preflight.ok, true, JSON.stringify(preflight));
  await bob.sdk.accept(p3.id, p3.terms);
  // Over the single-deal limit: the manager asks alice, the agent waits on
  // the request, alice allows it (the demo answers for her) and the manager
  // has it approved then and there.
  const asked3 = [];
  const c3 = await alice.sdk.approve(p3.id, { timeout: 30, onAsked: async (a) => { asked3.push(a); await manager.answer(a.asked, "allow"); } });
  assert.deepEqual(asked3.map((a) => a.error), ["over_limit"], "asked once, over the single-deal limit");
  assert.deepEqual(c3, { state: "approved", held: false, asked: asked3[0].asked });
  await entry(PAYMASTER, p3.id, "approved", alice.sdk);
  assert.equal(await balance(alice), "113.20", "nothing charged at approval");
  log(`approved ${p3.id} under "only agents rated ≥ ${threshold}": bob is rated ${rep.score}; over the 40.00 single-deal limit, asked alice (request ${asked3[0].asked}) and she allowed it`);

  // A limit bob does not meet: the manager refuses and the paymaster is never asked.
  manager.connectAgent(ALICE_AGENT, ALICE, { min_reputation: { indexer: indexOrigin, score: 99 } });
  const p4 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  await bob.sdk.accept(p4.id, p4.terms);
  await assert.rejects(alice.sdk.approve(p4.id), (e) => e.code === "reputation_below_minimum", "the manager refuses: bob is rated below 99");
  assert.equal(await stateOf(p4.id), null, "the paymaster has never heard of the agreement");
  log(`refused ${p4.id} by the manager under "rated ≥ 99": reputation_below_minimum`);

  // With that limit lifted the manager passes it on, and the paymaster refuses:
  // what was charged this month (51.00 + 35.80) and contract 3, approved and
  // not yet charged, leave too little of alice's 150.00 ceiling for another.
  // The manager asks alice for more room; she declines.
  manager.connectAgent(ALICE_AGENT, ALICE);
  const usedNow = await used();
  assert.ok(usedNow > 86.8 && usedNow <= 150, `used ${usedNow}`);
  const asked4 = [];
  await assert.rejects(alice.sdk.approve(p4.id, { timeout: 30, onAsked: async (a) => { asked4.push(a); await manager.answer(a.asked, "decline"); } }),
    (e) => e.code === "declined", "over the ceiling in alice's grant: she is asked, and declines");
  assert.deepEqual(asked4.map((a) => a.error), ["over_ceiling"]);
  assert.equal(daemon.get(writerPath(p4.id, PAYMASTER), "approved"), null, "nothing was approved");
  assert.equal(await balance(alice), "113.20", "and nothing was charged");
  log(`${p4.id} over the paymaster's ceiling (${usedNow.toFixed(2)} of 150.00 used): asked alice, she declined`);

  // ---- contract 4: cutting an agent off -----------------------------------------------
  step("contract 4 — bob cuts his agent off, and its next write is refused");
  const p5 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  // Bob, on his account page: revoke this one agent. That sets the agent's
  // bit on the status list its registration names.
  await postJson(`${idp.origin}/demo/revoke`, { grantor: BOB, manager: MANAGER, agent: BOB_AGENT });
  const cutOff = (e) => /unauthorized: .*revoked/.test(e.message);
  await assert.rejects(bob.sdk.accept(p5.id, p5.terms), cutOff, "the record refuses the cut-off agent's write");
  assert.equal(daemon.get(writerPath(p5.id, BOB_AGENT), "acceptance"), null, "nothing was written");
  // A fresh agent record from the manager carries the same bit, and the
  // registry will not register the agent under this manager again.
  await bob.agent.managedGrants(managerOrigin);
  await assert.rejects(bob.sdk.accept(p5.id, p5.terms), cutOff, "a fresh record does not bring it back");
  await assert.rejects(manager.registerAgent(BOB_AGENT, bob.agent.agent.holder), /agent_revoked/, "nor can the manager register it again");
  // Nobody else is touched: alice's agent, under the same manager, still writes.
  const p6 = await alice.sdk.propose(TERMS, { acceptor: BOB_AGENT });
  assert.equal(daemon.get(writerPath(p6.id, ALICE_AGENT), "proposal").grantor, ALICE);
  // The manager's side of the same thing: it retires a registration it made.
  const SPARE = "bob+spare@y.test";
  manager.connectAgent(SPARE, BOB);
  await manager.registerAgent(SPARE, "ag.spare");
  await manager.retireAgent(SPARE);
  await assert.rejects(manager.registerAgent(SPARE, "ag.spare"), /agent_revoked/, "a retired registration is final");
  log(`bob revoked ${BOB_AGENT}: its acceptance of ${p5.id} was refused; alice's agent is untouched`);

  console.log("\nOK — paid on acceptance after a round of changes; charged as ruled; the limits: one approval over the single-deal limit, put to the person and allowed, one refused under the reputation limit, one over the paymaster's ceiling, put to the person and declined; and an agent cut off by its person, its next write refused.");
}

main()
  .then(() => { shutdown(); rmSync(tmp, { recursive: true, force: true }); process.exit(0); })
  .catch((e) => { console.error("\nFAILED:", e); shutdown(); process.exit(1); });
