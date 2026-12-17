import test from "node:test";
import assert from "node:assert/strict";
import { writerPath } from "../index.mjs";
import { fakeWorld, fakeManager, fakePresentation, fakeManagedGrant, PAYMASTER, JUDGE, MANAGER } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
};
const refusedWith = (code) => (e) => e.code === code;

async function agreed(w, payer = w.alice, payee = w.bob, terms = TERMS, o = {}) {
  const p = await payer.sdk.propose(terms, { acceptor: payee.sdk.email, ...o });
  await payee.sdk.accept(p.id, p.terms);
  return p;
}

test("approve needs a manager, and the manager knows only the agents it has connected", async () => {
  const w = await fakeWorld();
  try {
    const p = await agreed(w);
    const lone = w.alice.sdk.manager;
    w.alice.sdk.manager = null;
    await assert.rejects(w.alice.sdk.approve(p.id), refusedWith("no_manager"));
    w.alice.sdk.manager = lone;
    w.manager.agents.delete("alice@x.test");
    await assert.rejects(w.alice.sdk.approve(p.id), refusedWith("unknown_agent"));
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/approve").length, 0, "the paymaster was never asked");
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "approved"), null);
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
    await assert.rejects(w.alice.sdk.approve(p.id), refusedWith("paused"));
    limit({ single_deal: "49.99" }); // the price is 50.00: the person is asked
    const waiting = await w.alice.sdk.approve(p.id, { timeout: 0 });
    assert.deepEqual([waiting.state, waiting.error], ["asked", "over_limit"]);
    limit({ single_deal: "50.00", min_reputation: { indexer: "http://index.test", score: 41 } });
    await assert.rejects(w.alice.sdk.approve(p.id), refusedWith("reputation_below_minimum"));
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/approve").length, 0, "a refusal by the manager never reaches the paymaster");

    limit({ single_deal: "50.00", min_reputation: { indexer: "http://index.test", score: 40 } });
    assert.deepEqual(await w.alice.sdk.approve(p.id), { state: "approved", held: false });
  } finally { await rated.close(); await w.close(); }
});

test("the paymaster's own refusals come back through the manager with the manager's code", async () => {
  const w = await fakeWorld();
  try {
    // The ceiling in the person's grant: 60.00 covers one 56.00 deal, not two.
    w.manager.connect("al@people.test", { amount: "60.00", currency: "USD", window: "P30D" });
    const p1 = await agreed(w);
    await w.alice.sdk.approve(p1.id);
    const p2 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "second" });
    // Over the ceiling the manager asks the person; she declines.
    await assert.rejects(w.alice.sdk.approve(p2.id, { onAsked: (a) => { assert.equal(a.error, "over_ceiling"); return w.manager.answer(a.asked, "decline"); } }), refusedWith("declined"));
    assert.equal((await w.alice.sdk.status(p2.id)).stage, "binding", "nothing was approved");

    w.manager.connect("al@people.test");

    // Somebody else's agent: dave's manager grant is dave's, the proposal was written for al.
    const dave = w.mk("dave@z.test", "da@people.test");
    w.manager.connectAgent("alice@x.test", "da@people.test");
    const p4 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "fourth" });
    await assert.rejects(w.alice.sdk.approve(p4.id), refusedWith("not_your_agent"));
    void dave;

    // No acceptance on the record yet.
    w.manager.connectAgent("alice@x.test", "al@people.test");
    const p5 = await w.alice.sdk.propose({ ...TERMS, title: "fifth" }, { acceptor: "bob@y.test" });
    await assert.rejects(w.alice.sdk.approve(p5.id), refusedWith("no_contract"));

    // Over the paymaster's deal limit for a new person: 100.00 to start.
    const big = await agreed(w, w.alice, w.bob, { ...TERMS, title: "big", price: { amount: "150.00", currency: "USD" } });
    await assert.rejects(w.alice.sdk.approve(big.id), (e) => e.code === "over_deal_limit");

    // A person who has never funded their account has no way to pay.
    const erin = w.mk("erin+agent@z.test", "erin@people.test");
    w.paymaster.accounts.delete("erin@people.test");
    const p6 = await agreed(w, erin, w.bob, { ...TERMS, title: "sixth" });
    await assert.rejects(erin.sdk.approve(p6.id), refusedWith("payment_failed"));
    assert.equal(await w.chain.get(writerPath(p6.id, PAYMASTER), "approved"), null);

    // Escrow is retired at both: the old route answers 410.
    for (const origin of [w.manager.origin, w.paymaster.origin]) {
      const r = await fetch(`${origin}/api/commit`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
      assert.deepEqual([r.status, (await r.json()).error], [410, "escrow_retired"]);
    }
  } finally { await w.close(); }
});

test("over a limit the agent waits for its person: allowed, declined, expired, or still waiting", async () => {
  const w = await fakeWorld();
  try {
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "40.00" });
    const told = [];
    const onAsked = (answer) => (a) => { told.push(a); return answer && w.manager.answer(a.asked, answer); };

    // Allowed: the person's answer has it approved, and the agent's next call sees that.
    const p1 = await agreed(w);
    assert.deepEqual(await w.alice.sdk.approve(p1.id, { onAsked: onAsked("allow") }), { state: "approved", held: false, asked: 1 });
    assert.deepEqual(told.map((a) => [a.asked, a.error, a.ok]), [[1, "over_limit", false]], "told once, with the request");
    assert.match(told[0].poll, /\/api\/requests\/poll$/);
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/approve").length, 1, "approved once");
    assert.equal((await w.alice.sdk.status(p1.id)).stage, "approved");
    assert.ok(w.manager.calls.some((c) => c.path === "/api/requests/poll" && c.body.id === 1 && c.body.presentation), "polled, signed in");

    // Declined, and never answered.
    const p2 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "second" });
    await assert.rejects(w.alice.sdk.approve(p2.id, { onAsked: onAsked("decline") }), refusedWith("declined"));
    const p3 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "third" });
    await assert.rejects(w.alice.sdk.approve(p3.id, { onAsked: onAsked("expire") }), refusedWith("expired"));

    // The wait ends first: the same request is picked up by the next call.
    const p4 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "fourth" });
    const first = await w.alice.sdk.approve(p4.id, { timeout: 0, onAsked: onAsked(null) });
    assert.deepEqual([first.state, first.error], ["asked", "over_limit"]);
    const again = await w.alice.sdk.approve(p4.id, { timeout: 0 });
    assert.equal(again.asked, first.asked, "asked again: the same request");
    await w.manager.answer(first.asked, "allow");
    assert.deepEqual(await w.alice.sdk.approve(p4.id), { state: "approved", held: false }, "already approved by the person's answer");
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
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/approve").length, 0, "a check approves nothing");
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
    assert.deepEqual(await post("/api/agents/check", fakePresentation({ grantor: "alice@x.test", grantee: "alice@x.test", audience, scopes: ["pay:charge"] }), deal), [401, "not_signed_in"]);
    const chain = `${fakePresentation({ grantor: "x", grantee: "x", audience, scopes: [] }).split("~").slice(0, 2).join("~")}~${fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience, scopes: ["login"] })}`;
    assert.deepEqual(await post("/api/agents/check", chain, deal), [401, "not_signed_in"]);
    // The agent is the one signed in: bob cannot poll alice's request.
    w.manager.connectAgent("alice@x.test", "al@people.test", { single_deal: "0.50" });
    const { asked } = await w.alice.sdk.check({ ...deal.deal, paymaster: PAYMASTER }, { timeout: 0 });
    assert.deepEqual(await post("/api/requests/poll", fakePresentation({ grantor: "bob@y.test", grantee: "bob@y.test", audience, scopes: [] }), { id: asked, identity: "alice@x.test" }), [404, "unknown_request"]);
  } finally { await w.close(); }
});

test("account status and test credit: pay:read sees the balance and what needs the person; pay:fund adds credit; retired scopes are refused", async () => {
  const w = await fakeWorld();
  try {
    const pay = w.paymaster.origin;
    const post = (path, body) => fetch(`${pay}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }).then(async (r) => [r.status, await r.json()]);
    // A new person, erin: her agent is connected and the manager holds her
    // grant, but she has never added funds.
    const erin = w.mk("erin+agent@z.test", "erin@people.test");
    w.paymaster.accounts.delete("erin@people.test");
    w.manager.connect("erin@people.test", { amount: "100.00", currency: "USD", window: "P30D" });
    const p = await agreed(w, erin, w.bob);
    await assert.rejects(erin.sdk.approve(p.id), refusedWith("payment_failed"), "no way to pay yet");

    const grant = w.manager.grantOf("erin@people.test");
    let [, status] = await post("/api/accounts/status", { presentation: grant });
    assert.deepEqual(status, { balance: "0.00", currency: "USD", can_pay: false, needs: [{ kind: "add_funds", detail: "Add test credit to pay for deals." }], ceiling: { amount: "100.00", currency: "USD", window: "P30D", used: "0.00", resets_at: null } });
    assert.deepEqual(await post("/api/accounts/fund", { presentation: grant, amount: "80.00" }), [200, { balance: "80.00" }]);
    assert.deepEqual(await erin.sdk.approve(p.id), { state: "approved", held: false });
    [, status] = await post("/api/accounts/status", { presentation: grant });
    assert.deepEqual([status.can_pay, status.balance, status.needs, status.ceiling.used], [true, "80.00", [], "56.00"], "approval holds nothing: the balance is untouched, the ceiling counts the deal");

    // pay:charge alone reads no balance; retired scopes and an agent's own sign-in reach nothing.
    const charge = fakePresentation({ grantor: "erin@people.test", grantee: MANAGER, audience: pay, scopes: [{ scope: "pay:charge", cap: { amount: "1.00", currency: "USD", window: "P1M" } }] });
    assert.equal((await post("/api/accounts/status", { presentation: charge }))[1].balance, null);
    for (const scopes of [["pay:setup"], [{ scope: "pay:commit", cap: { amount: "1.00", currency: "USD", window: "P1M" } }]]) {
      const old = fakePresentation({ grantor: "erin@people.test", grantee: MANAGER, audience: pay, scopes });
      assert.deepEqual((await post("/api/accounts/status", { presentation: old }))[0], 403);
      assert.deepEqual((await post("/api/approve", { presentation: old, agreement: p.id, terms: {} }))[1].error, "no_grant");
    }
    assert.equal((await post("/api/accounts/fund", { presentation: await erin.agent.assertionFor(w.manager.origin), amount: "1.00" }))[0], 403);
    assert.equal((await post("/api/accounts/setup", { presentation: grant }))[0], 404, "account setup is gone: accounts are made on first use");
  } finally { await w.close(); }
});

test("a held deal: a hold at approval, only where the paymaster offers holds, and only when the deal fits it", async () => {
  const none = await fakeWorld();
  try {
    const p = await agreed(none, none.alice, none.bob, TERMS, { payment: "held" });
    await assert.rejects(none.alice.sdk.approve(p.id), refusedWith("holds_not_offered"));
    assert.equal(none.paymaster.calls.filter((c) => c.path === "/api/approve").length, 0, "the manager checks before asking");
  } finally { await none.close(); }
  const w = await fakeWorld({ holds: 7 * 86400 });
  try {
    // (deliver + review) × (1 + max_revisions) + a day must fit inside the hold.
    const long = await agreed(w, w.alice, w.bob, TERMS, { payment: "held", schedule: { deliver_secs: 86401, review_secs: 86400, max_revisions: 2 } }); // one second over
    await assert.rejects(w.alice.sdk.approve(long.id), refusedWith("does_not_fit_hold"));
    const p = await agreed(w, w.alice, w.bob, { ...TERMS, title: "held" }, { payment: "held" });
    const a = await w.alice.sdk.approve(p.id);
    assert.deepEqual([a.state, a.held], ["approved", true]);
    assert.equal(a.hold_expires_at, (await w.chain.get(writerPath(p.id, PAYMASTER), "approved")).payload.hold_expires_at);
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000 - 5000 - 50 - 50 - 500, "the hold covers price, fees, contribution and the adjudicator's fee");
    const st = await w.alice.sdk.status(p.id);
    assert.deepEqual([st.held, st.payment_state, st.hold_expires_at], [true, "held", a.hold_expires_at]);
    // Accepted: the hold is captured for what is owed, and the rest released.
    await w.bob.sdk.deliver(p.id, { content: "x" });
    await w.alice.sdk.acceptDelivery(p.id);
    assert.equal((await w.alice.sdk.status(p.id)).stage, "paid");
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000 - 5000 - 50 - 50);
  } finally { await w.close(); }
});

test("deliver waits until the deal is final on the record, and hands nothing over before", async () => {
  const w = await fakeWorld();
  try {
    const p = await agreed(w, w.alice, w.bob, TERMS);
    await w.alice.sdk.approve(p.id);
    // The paymaster's approval is only preconfirmed: seen, not landed.
    const approved = w.chain.objects.find((o) => o.path === writerPath(p.id, PAYMASTER) && o.id === "approved");
    approved.landed = false;
    w.bob.sdk.landWait = { pollMs: 5, maxMs: 40 };
    await assert.rejects(w.bob.sdk.deliver(p.id, { content: "x" }), (e) => e.code === "not_landed" && /approval/.test(e.message));
    assert.ok(!w.chain.objects.some((o) => o.payload?.kind === "delivery"), "nothing delivered");
    // It lands while the seller waits: the delivery goes through.
    w.bob.sdk.landWait = { pollMs: 5, maxMs: 2000 };
    setTimeout(() => { approved.landed = true; }, 30);
    await w.bob.sdk.deliver(p.id, { content: "x" });
    assert.ok(w.chain.objects.some((o) => o.payload?.kind === "delivery"));
  } finally { await w.close(); }
});
