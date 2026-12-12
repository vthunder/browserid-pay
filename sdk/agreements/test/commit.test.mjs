import test from "node:test";
import assert from "node:assert/strict";
import { writerPath } from "../index.mjs";
import { fakeWorld, fakeManager, fakePresentation, fakeManagedGrant, PAYMASTER, JUDGE, MANAGER } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries", deadline_at: 1_900_000_000 }],
  price: { amount: "50.00", currency: "USD" },
};
const refusedWith = (code) => (e) => e.code === code;

async function agreed(w, payer = w.alice, payee = w.bob, terms = TERMS) {
  const p = await payer.sdk.propose(terms, { acceptor: payee.sdk.email });
  await payee.sdk.accept(p.id, p.terms);
  return p;
}

test("commit needs a manager, and the manager knows only the agents it has connected", async () => {
  const w = await fakeWorld();
  try {
    const p = await agreed(w);
    const lone = w.alice.sdk.manager;
    w.alice.sdk.manager = null;
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("no_manager"));
    w.alice.sdk.manager = lone;
    w.manager.agents.delete("alice@x.test");
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("unknown_agent"));
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/commit").length, 0, "the paymaster was never asked");
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "committed"), null);
  } finally { await w.close(); }
});

test("the manager applies the limits a person set for the agent", async () => {
  const w = await fakeWorld();
  const scores = { "bob@y.test": 40 };
  const rated = await fakeManager(w.chain, { paymaster: w.paymaster.origin, reputation: async (subject) => scores[subject] });
  try {
    rated.connect("al@people.test");
    w.alice.sdk.manager = rated.origin;
    const p = await agreed(w);
    const limit = (limits) => rated.connectAgent("alice@x.test", "al@people.test", limits);

    limit({ paused: true });
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("paused"));
    limit({ single_deal: "49.99" }); // the price is 50.00: the person is asked
    const waiting = await w.alice.sdk.commit(p.id, { timeout: 0 });
    assert.deepEqual([waiting.state, waiting.error], ["asked", "over_limit"]);
    limit({ single_deal: "50.00", min_reputation: { indexer: "http://index.test", score: 41 } });
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("reputation_below_minimum"));
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/commit").length, 0, "a refusal by the manager never reaches the paymaster");

    limit({ single_deal: "50.00", min_reputation: { indexer: "http://index.test", score: 40 } });
    assert.deepEqual(await w.alice.sdk.commit(p.id), { state: "committed" });
  } finally { await rated.close(); await w.close(); }
});

test("the paymaster's own refusals come back through the manager with the manager's code", async () => {
  const w = await fakeWorld();
  try {
    // The ceiling in the person's grant: 60.00 covers one 56.00 deal, not two.
    w.manager.connect("al@people.test", { amount: "60.00", currency: "USD", window: "P30D" });
    const p1 = await agreed(w);
    await w.alice.sdk.commit(p1.id);
    const p2 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "second" });
    // Over the ceiling the manager asks the person; she declines.
    await assert.rejects(w.alice.sdk.commit(p2.id, { onAsked: (a) => { assert.equal(a.error, "over_ceiling"); return w.manager.answer(a.asked, "decline"); } }), refusedWith("declined"));
    assert.equal((await w.alice.sdk.status(p2.id)).stage, "binding", "nothing was committed");

    // The other side cannot be paid here.
    const carol = w.mk("carol@z.test", "ca@people.test");
    w.paymaster.account("ca@people.test", { can_be_paid: false });
    w.manager.connect("al@people.test");
    const p3 = await agreed(w, w.alice, carol);
    await assert.rejects(w.alice.sdk.commit(p3.id), refusedWith("counterparty_not_set_up"));

    // Somebody else's agent: dave's manager grant is dave's, the proposal was written for al.
    const dave = w.mk("dave@z.test", "da@people.test");
    w.manager.connectAgent("alice@x.test", "da@people.test");
    const p4 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "fourth" });
    await assert.rejects(w.alice.sdk.commit(p4.id), refusedWith("not_your_agent"));
    void dave;

    // No acceptance on the record yet.
    w.manager.connectAgent("alice@x.test", "al@people.test");
    const p5 = await w.alice.sdk.propose({ ...TERMS, title: "fifth" }, { acceptor: "bob@y.test" });
    await assert.rejects(w.alice.sdk.commit(p5.id), refusedWith("no_contract"));

    // An adjudicator with no account here.
    w.paymaster.account(JUDGE, { can_be_paid: false });
    await assert.rejects(w.alice.sdk.commit(p4.id), refusedWith("adjudicator_not_set_up"));
  } finally { await w.close(); }
});

test("over a limit the agent waits for its person: allowed, declined, expired, or still waiting", async () => {
  const w = await fakeWorld();
  try {
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "40.00" });
    const told = [];
    const onAsked = (answer) => (a) => { told.push(a); return answer && w.manager.answer(a.asked, answer); };

    // Allowed: the person's answer commits it, and the agent's next call sees that.
    const p1 = await agreed(w);
    assert.deepEqual(await w.alice.sdk.commit(p1.id, { onAsked: onAsked("allow") }), { state: "committed", asked: 1 });
    assert.deepEqual(told.map((a) => [a.asked, a.error, a.ok]), [[1, "over_limit", false]], "told once, with the request");
    assert.match(told[0].poll, /\/api\/requests\/poll$/);
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/commit").length, 1, "committed once");
    assert.equal((await w.alice.sdk.status(p1.id)).stage, "active");
    assert.ok(w.manager.calls.some((c) => c.path === "/api/requests/poll" && c.body.id === 1 && c.body.presentation), "polled, signed in");

    // Declined, and never answered.
    const p2 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "second" });
    await assert.rejects(w.alice.sdk.commit(p2.id, { onAsked: onAsked("decline") }), refusedWith("declined"));
    const p3 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "third" });
    await assert.rejects(w.alice.sdk.commit(p3.id, { onAsked: onAsked("expire") }), refusedWith("expired"));

    // The wait ends first: the same request is picked up by the next call.
    const p4 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "fourth" });
    const first = await w.alice.sdk.commit(p4.id, { timeout: 0, onAsked: onAsked(null) });
    assert.deepEqual([first.state, first.error], ["asked", "over_limit"]);
    const again = await w.alice.sdk.commit(p4.id, { timeout: 0 });
    assert.equal(again.asked, first.asked, "asked again: the same request");
    await w.manager.answer(first.asked, "allow");
    assert.deepEqual(await w.alice.sdk.commit(p4.id), { state: "committed" }, "already committed by the person's answer");
  } finally { await w.close(); }
});

test("check: the pre-flight, inside the limits, asked, then allowed or declined", async () => {
  const w = await fakeWorld();
  try {
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "40.00" });
    const deal = (amount) => ({ counterparty: "bob@y.test", paymaster: PAYMASTER, price: { amount, currency: "USD" }, fees: { paymaster: "0.50", adjudicator: "5.00" } });
    assert.deepEqual(await w.alice.sdk.check(deal("30.00")), { ok: true, deal: { currency: "USD", total: "35.50" } });
    const asked = await w.alice.sdk.check(deal("50.00"), { timeout: 0 });
    assert.deepEqual([asked.ok, asked.error, asked.waiting, typeof asked.asked], [false, "over_limit", true, "number"]);
    const allowed = await w.alice.sdk.check(deal("50.00"), { onAsked: (a) => w.manager.answer(a.asked, "allow") });
    assert.equal(allowed.ok, true);
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "40.00" });
    w.manager.requests.clear();
    const declined = await w.alice.sdk.check(deal("50.00"), { onAsked: (a) => w.manager.answer(a.asked, "decline") });
    assert.deepEqual([declined.ok, declined.status], [false, "declined"]);
    w.manager.connectAgent("alice@x.test", "al@people.test", { paused: true });
    assert.deepEqual([(await w.alice.sdk.check(deal("1.00"))).ok, (await w.alice.sdk.check(deal("1.00"))).error], [false, "paused"]);
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/commit").length, 0, "a check commits nothing");
  } finally { await w.close(); }
});

test("only the agent signed in as itself is heard by the manager", async () => {
  const w = await fakeWorld();
  try {
    const post = (path, presentation, body = {}) => fetch(`${w.manager.origin}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ presentation, ...body }) }).then(async (r) => [r.status, (await r.json()).error]);
    const deal = { deal: { counterparty: "bob@y.test", price: { amount: "1.00", currency: "USD" }, fees: { paymaster: "0.50", adjudicator: "5.00" } } };
    const audience = w.manager.origin;
    // Its own grant, or `login`: heard.
    assert.deepEqual(await post("/api/agents/check", fakePresentation({ grantor: "alice@x.test", grantee: "alice@x.test", audience, scopes: [] }), deal), [200, undefined]);
    assert.deepEqual(await post("/api/agents/check", fakePresentation({ grantor: MANAGER, grantee: "alice@x.test", audience, scopes: ["login"] }), deal), [200, undefined]);
    // Its person's grant without `login`, a `pay:` scope, a managed agent's chain: not.
    assert.deepEqual(await post("/api/agents/check", fakePresentation({ grantor: "al@people.test", grantee: "alice@x.test", audience, scopes: ["action:post"] }), deal), [401, "not_signed_in"]);
    assert.deepEqual(await post("/api/agents/check", fakePresentation({ grantor: "alice@x.test", grantee: "alice@x.test", audience, scopes: ["pay:commit"] }), deal), [401, "not_signed_in"]);
    const chain = `${fakePresentation({ grantor: "x", grantee: "x", audience, scopes: [] }).split("~").slice(0, 2).join("~")}~${fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience, scopes: ["login"] })}`;
    assert.deepEqual(await post("/api/agents/check", chain, deal), [401, "not_signed_in"]);
    // The agent is the one signed in: bob cannot poll alice's request.
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "0.50" });
    const { asked } = await w.alice.sdk.check({ ...deal.deal, paymaster: PAYMASTER }, { timeout: 0 });
    assert.deepEqual(await post("/api/requests/poll", fakePresentation({ grantor: "bob@y.test", grantee: "bob@y.test", audience, scopes: [] }), { id: asked, identity: "alice@x.test" }), [404, "unknown_request"]);
  } finally { await w.close(); }
});

test("account setup: a manager holding pay:setup gets a one-time link, and the form records the choices", async () => {
  const w = await fakeWorld();
  try {
    const pay = w.paymaster.origin;
    const post = (path, body) => fetch(`${pay}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }).then(async (r) => [r.status, await r.json()]);
    // A new person, erin: her agent is connected and the manager holds her
    // grant, but her account at the paymaster is not set up.
    const erin = w.mk("erin+agent@z.test", "erin@people.test");
    w.paymaster.accounts.delete("erin@people.test");
    w.manager.connect("erin@people.test", { amount: "100.00", currency: "USD", window: "P30D" });
    const p = await agreed(w, erin, w.bob);
    await assert.rejects(erin.sdk.commit(p.id), refusedWith("payment_failed"), "no way to pay yet");

    const grant = w.paymaster.calls.findLast((c) => c.path === "/api/commit").body.presentation;
    const [, setup] = await post("/api/accounts/setup", { presentation: grant });
    assert.match(setup.setup_url, new RegExp(`^${pay}/setup\\?t=`));
    assert.equal(setup.expires_in, 600);
    const form = () => fetch(setup.setup_url, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" }, body: "pay=on&payout=on" });
    assert.equal((await form()).status, 200);
    assert.equal((await form()).status, 404, "the link works once");
    const [, status] = await post("/api/accounts/status", { presentation: grant });
    assert.deepEqual(status, { can_pay: true, can_be_paid: true, ceiling: { amount: "100.00", currency: "USD", window: "P30D", used: "0.00", resets_at: null } });

    assert.deepEqual(await erin.sdk.commit(p.id), { state: "committed" });
    assert.equal((await post("/api/accounts/status", { presentation: grant }))[1].ceiling.used, "56.00");
    // An agent's own sign-in is not a grant.
    const [code, refused] = await post("/api/accounts/setup", { presentation: await erin.agent.assertionFor(w.manager.origin) });
    assert.equal(code, 403);
    assert.equal(refused.error, "no_grant");
  } finally { await w.close(); }
});
