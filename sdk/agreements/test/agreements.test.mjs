import test from "node:test";
import assert from "node:assert/strict";
import { Agreements, MemoryChain, contractAudience, totalOf, generateSealingKey, open, canonicalize, agreementId, isAgreementId, writerPath, evidencePath, termsParts } from "../index.mjs";
import { FakeAgent, fakeVerify, fakeServers } from "./fakes.mjs";

const REPO = "sbo+raw://avail:turing:506/";

function world(servers) {
  const chain = new MemoryChain();
  const judgeKey = generateSealingKey();
  chain.put("/sys/", "contribution", { recipient: "fund@dsp.fyi", suggested_percentage: 1.0 });
  chain.put("/providers/paymasters/escrow@dsp.fyi/", "listing", { v: 1, identity: "escrow@dsp.fyi", origin: servers.origin, price: { amount: "0.50", currency: "USD" } });
  chain.put("/providers/adjudicators/judge@dsp.fyi/", "listing", { v: 1, identity: "judge@dsp.fyi", origin: servers.origin, price: { amount: "5.00", currency: "USD" }, sealing_key: judgeKey.publicKey });
  const mk = (email) => {
    const agent = new FakeAgent(email);
    return { agent, sdk: new Agreements({ agent, chain, repo: REPO, verify: fakeVerify, obtainWarrants: agent.obtainAll, http: fetch }) };
  };
  return { chain, judgeKey, alice: mk("alice@x.test"), bob: mk("bob@y.test") };
}

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries", deadline_at: 1_900_000_000 }],
  price: { amount: "50.00", currency: "USD" },
  evidence: "a delivery commitment plus the summaries sent off-chain",
};

test("propose → accept → fund → deliver → settle", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    assert.ok(isAgreementId(p.id), p.id);
    assert.equal(p.id, agreementId(p.proposal), "the id is the proposal's hash");
    assert.equal(p.proposal.id, undefined, "the proposal carries no id");
    assert.equal(p.terms.id, undefined, "nor do the terms");
    assert.deepEqual(Object.keys(termsParts(p.terms).money).sort(), ["contribution", "fees", "latest_deadline_at", "price", "salt", "v"]);
    assert.equal(p.terms.fees.paymaster, "0.50");
    assert.equal(p.terms.fees.adjudicator, "5.00");
    assert.equal(p.terms.contribution.percentage, 1);
    assert.equal(totalOf(p.terms), 5000 + 50 + 500 + 50);
    assert.equal(p.proposal.commitment, p.commitment);
    assert.equal(p.proposal.terms, undefined, "commitment mode hides terms");
    assert.deepEqual(p.proposal.roles, { payer: "alice@x.test", payee: "bob@y.test" });
    // ONE consent card for alice's human, carrying every grant this agreement
    // needs: the contract, the standing ledger-write, and the judge's audience.
    assert.equal(w.alice.agent.cards.length, 1, "one card");
    const asks = w.alice.agent.cards[0];
    assert.equal(asks.length, 3);
    assert.deepEqual(asks.slice(0, 2).map((a) => a.audience), [contractAudience(p.id, REPO), REPO]);
    assert.deepEqual(asks[0].scopes, [{ scope: "contract:agreement", cap: { amount: "56.00", currency: "USD" }, counterparties: ["bob@y.test"] }]);
    // The ledger-write warrant. `/u/<email>/**` since the namespace move
    // (browserid-pay-4v59) — `/<email>/**` no longer matches what we write —
    // and `/communities/**` so the agent can take part in the forum. These are
    // what the HUMAN sees on the consent card, so pin them: widening this
    // silently is exactly what the card exists to prevent.
    assert.deepEqual(asks[1].scopes, [
      "action:post",
      "path:/agreements/**",
      "path:/u/alice@x.test/**",
      "path:/communities/**",
    ]);
    assert.deepEqual(asks[2].scopes, ["dispute"]);
    // On chain: the proposal at the proposer's own place under the id.
    assert.equal(writerPath(p.id, "alice@x.test"), `/agreements/${p.id}/alice@x.test/`);
    const onChain = await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal");
    assert.equal(onChain.author, "alice@x.test");
    assert.equal(onChain.payload.parties.proposer, "alice@x.test");
    assert.equal(onChain.headers["Content-Schema"], "agreement.proposal.v1");
    assert.match(onChain.headers["Public-Key"], /^mldsa44:[0-9a-f]{2624}$/);
    assert.ok(onChain.headers["Auth-Cert"].split("~").length === 4);
    // Sealed terms open with the judge's key to the canonical terms.
    assert.equal(open(p.sealed_terms, w.judgeKey.secretKey).toString(), canonicalize(p.terms));

    // Bob accepts with the terms alice sent off-chain.
    const a = await w.bob.sdk.accept(p.id, p.terms);
    assert.deepEqual(a.acceptance, { v: 1, id: p.id }, "the acceptance names the id and nothing else");
    assert.equal((await w.chain.get(writerPath(p.id, "bob@y.test"), "acceptance")).author, "bob@y.test");
    assert.equal((await w.bob.sdk.status(p.id)).stage, "binding");

    // Alice (payer) funds → paymaster lock.
    const lock = await w.alice.sdk.fund(p.id);
    assert.equal(lock.state, "locked");
    const lockCall = servers.calls.find((c) => c.url === "/api/escrow/lock");
    assert.equal(agreementId(lockCall.body.proposal), p.id);
    assert.equal(lockCall.body.money.id, undefined, "the money part carries no id");
    assert.equal(open(lockCall.body.sealed_terms, w.judgeKey.secretKey).toString(), canonicalize(p.terms));
    assert.equal(lockCall.body.presentation.split("~").length, 4);
    w.chain.put(writerPath(p.id, "escrow@dsp.fyi"), "lock", { v: 1, id: p.id, locked_at: 1 }, "escrow@dsp.fyi");
    assert.equal((await w.alice.sdk.status(p.id)).stage, "active");

    // Bob delivers, alice settles.
    const d = await w.bob.sdk.deliver(p.id, { content: { summaries: ["…"] }, note: "done" });
    assert.match(d.evidence.commitment, /^sha256:/);
    assert.equal((await w.chain.get(evidencePath(p.id, "bob@y.test"), d.evidence_id)).author, "bob@y.test", "evidence sits at its writer's place");
    assert.equal(d.evidence.content, undefined);
    assert.equal((await w.alice.sdk.status(p.id)).stage, "delivered");
    const s = await w.alice.sdk.settle(p.id, { note: "thanks" });
    assert.equal(s.release.state, "released");
    const st = await w.bob.sdk.status(p.id);
    assert.equal(st.stage, "settled");
    assert.deepEqual(st.evidence.map((e) => e.kind), ["delivery", "acknowledgement"]);
    assert.equal(st.escrow.state, "released");
  } finally { await servers.close(); }
});

test("dispute freezes escrow and files with the judge", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", payer: "bob@y.test" });
    assert.deepEqual(p.proposal.roles, { payer: "bob@y.test", payee: "alice@x.test" }, "payment runs either direction");
    await w.bob.sdk.accept(p.id, p.terms);
    await assert.rejects(w.alice.sdk.fund(p.id), /not_payer/);
    await w.bob.sdk.fund(p.id);
    const d = await w.alice.sdk.dispute(p.id, { note: "never paid" });
    assert.equal(d.frozen.state, "disputed");
    assert.equal(d.filed.filed, true);
    const filed = servers.calls.find((c) => c.url === "/api/dispute");
    assert.equal(filed.body.contract_id, p.id);
    assert.ok(filed.body.sealed_terms, "sealed terms reach the judge");
    assert.equal((await w.bob.sdk.status(p.id)).stage, "disputed");
  } finally { await servers.close(); }
});

test("accept refuses a bad commitment, a wrong party, an undersized cap", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await assert.rejects(w.bob.sdk.accept(p.id, { ...p.terms, price: { amount: "1.00", currency: "USD" } }), /commitment_mismatch/);
    const carol = new FakeAgent("carol@z.test");
    const csdk = new Agreements({ agent: carol, chain: w.chain, repo: REPO, verify: fakeVerify, obtainWarrants: carol.obtainAll });
    await assert.rejects(csdk.accept(p.id, p.terms), /not_acceptor/);
    // A proposer whose cap is too small is no longer caught at accept: the
    // proposal carries no credential to inspect (browserid-pay-3a8p), so the
    // acceptor cannot pre-flight it. The cap is enforced where the money moves
    // — the paymaster refuses the LOCK — so the worst case is a wasted
    // acceptance, never work done for a payer who cannot pay.
    const p2 = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    const acc = await w.bob.sdk.accept(p2.id, p2.terms);
    assert.ok(acc.acceptance, "accept succeeds without inspecting the proposer's grant");
    assert.equal(acc.acceptance.bundle, undefined, "no presentation is embedded in the acceptance");
  } finally { await servers.close(); }
});

test("each writer has its own place: junk elsewhere is refused or ignored", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const mallory = new FakeAgent("mallory@z.test");
    const msdk = new Agreements({ agent: mallory, chain: w.chain, repo: REPO, verify: fakeVerify, obtainWarrants: mallory.obtainAll });
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });

    // The record refuses a write into someone else's place, and one straight under the id.
    await assert.rejects(msdk.post(writerPath(p.id, "bob@y.test"), "acceptance", { v: 1, id: p.id }), /policy/);
    await assert.rejects(msdk.post(`/agreements/${p.id}/`, "acceptance", { v: 1, id: p.id }), /policy/);
    assert.throws(() => w.chain.put(writerPath(p.id, "escrow@dsp.fyi"), "lock", { v: 1, id: p.id }, "mallory@z.test"), /policy/);

    // Under its own name a stranger may write anything; none of it counts.
    const at = writerPath(p.id, "mallory@z.test");
    await msdk.post(at, "proposal", { ...p.proposal, parties: { proposer: "mallory@z.test", acceptor: "bob@y.test" } });
    await msdk.post(at, "proposal2", p.proposal);
    await msdk.post(at, "acceptance", { v: 1, id: p.id });
    await msdk.post(at, "lock", { v: 1, id: p.id });
    await msdk.post(at, "ruling", { v: 1, id: p.id });
    await msdk.post(`${at}evidence/`, "ev_junk", { v: 1, id: p.id, kind: "dispute", by: "bob@y.test" });
    let st = await w.bob.sdk.status(p.id);
    assert.equal(st.stage, "proposed");
    assert.equal(st.proposal.parties.proposer, "alice@x.test");
    assert.deepEqual(st.evidence, []);
    assert.deepEqual(await msdk.mine(), [], "a copy of the proposal under another name makes nobody a party");

    // A party's own place holds only what that party may say.
    await w.bob.sdk.post(writerPath(p.id, "bob@y.test"), "ruling", { v: 1, id: p.id });
    await w.bob.sdk.post(evidencePath(p.id, "bob@y.test"), "ev_other", { v: 1, id: p.id, kind: "dispute", by: "alice@x.test" });
    st = await w.bob.sdk.status(p.id);
    assert.equal(st.ruling, null);
    assert.equal(st.stage, "proposed");

    // And the right party is not blocked by any of it.
    await w.bob.sdk.accept(p.id, p.terms);
    assert.equal((await w.alice.sdk.status(p.id)).stage, "binding");

    // A different proposal cannot sit under this id: it hashes to another one.
    const other = { ...p.proposal, expires_at: p.proposal.expires_at + 1 };
    assert.notEqual(agreementId(other), p.id);
    await assert.rejects(w.bob.sdk.status("agr_x"), /bad_id/);
  } finally { await servers.close(); }
});

test("a retried propose rebuilds the same payload, so the id does not move", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const terms = { ...TERMS, obligations: [{ by: "bob@y.test", what: "deliver summaries" }] }; // deadline defaulted from the clock
    // The human has not approved yet: the first call stops at the consent card.
    const real = w.alice.sdk.obtainWarrants;
    let asked;
    w.alice.sdk.obtainWarrants = async (grants) => { asked = grants; throw new Error("needs approval"); };
    const err = await w.alice.sdk.propose(terms, { acceptor: "bob@y.test" }).catch((e) => e);
    assert.match(err.message, /needs approval/);
    assert.deepEqual(Object.keys(err.resume).sort(), ["default_deadline_at", "expires_at", "salt"]);
    // Time passes on the record before the retry.
    w.chain.advance(500);
    w.alice.sdk.obtainWarrants = real;
    const p = await w.alice.sdk.propose(terms, { acceptor: "bob@y.test", ...err.resume });
    assert.equal(contractAudience(p.id, REPO), asked[0].audience, "the warrant asked for the first time names the id posted on the retry");
    assert.equal(p.proposal.expires_at, err.resume.expires_at);
    assert.equal(p.terms.obligations[0].deadline_at, err.resume.default_deadline_at);
    await w.bob.sdk.accept(p.id, p.terms);
  } finally { await servers.close(); }
});

test("public mode carries terms in the clear", async () => {
  const servers = await fakeServers();
  try {
    const w = world(servers);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", mode: "public" });
    assert.equal(p.proposal.commitment, undefined);
    assert.equal(p.proposal.terms.price.amount, "50.00");
    await w.bob.sdk.accept(p.id); // no off-chain terms needed
  } finally { await servers.close(); }
});

test("the record's clock: now() comes from /v1/head and fails closed; a pending entry has no time", async () => {
  const { DaemonChain } = await import("../index.mjs");
  const reply = (body, status = 200) => async () => new Response(JSON.stringify(body), { status });
  const urls = [];
  const chain = new DaemonChain({ daemon: "http://d.test", repo: REPO, http: async (u) => { urls.push(u); return reply({ block: 7, time: 1_765_000_000 })(); } });
  assert.equal(await chain.now(), 1_765_000_000);
  assert.match(urls[0], /^http:\/\/d\.test\/v1\/head\?repo=/);
  // No time, no answer: a caller must not be handed an invented "now".
  await assert.rejects(new DaemonChain({ daemon: "http://d.test", http: reply({ block: 7 }) }).now(), /no time/);
  await assert.rejects(new DaemonChain({ daemon: "http://d.test", http: reply({}, 503) }).now(), /503/);

  const view = (o) => new DaemonChain({ daemon: "http://d.test", http: reply(o) }).get("/p/", "x");
  const confirmed = await view({ path: "/p/", id: "x", value: {}, confirmed: true, block: 7, time: 1_765_000_000 });
  assert.equal(confirmed.block, 7);
  assert.equal(confirmed.time, 1_765_000_000);
  const pending = await view({ path: "/p/", id: "x", value: {}, confirmed: false, time: 1_765_000_000 });
  assert.equal(pending.time, null, "whatever the daemon says, an unconfirmed entry has no time");
});
