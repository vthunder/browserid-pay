import test from "node:test";
import assert from "node:assert/strict";
import { writerPath } from "../index.mjs";
import { fakeWorld, fakeManager, PAYMASTER, JUDGE } from "./fakes.mjs";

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
    limit({ max_per_deal: "55.99" }); // the deal is 56.00 with fees and contribution
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("over_agent_limit"));
    limit({ max_per_deal: "56.00", min_reputation: { indexer: "http://index.test", score: 41 } });
    await assert.rejects(w.alice.sdk.commit(p.id), refusedWith("reputation_below_minimum"));
    assert.equal(w.paymaster.calls.filter((c) => c.path === "/api/commit").length, 0, "a refusal by the manager never reaches the paymaster");

    limit({ max_per_deal: "56.00", min_reputation: { indexer: "http://index.test", score: 40 } });
    assert.deepEqual(await w.alice.sdk.commit(p.id), { state: "committed" });
  } finally { await rated.close(); await w.close(); }
});

test("the paymaster's own refusals come back through the manager with its code", async () => {
  const w = await fakeWorld();
  try {
    // The ceiling in the person's grant: 60.00 covers one 56.00 deal, not two.
    w.manager.connect("al@people.test", { amount: "60.00", currency: "USD", window: "P30D" });
    const p1 = await agreed(w);
    await w.alice.sdk.commit(p1.id);
    const p2 = await agreed(w, w.alice, w.bob, { ...TERMS, title: "second" });
    await assert.rejects(w.alice.sdk.commit(p2.id), refusedWith("over_ceiling"));
    assert.equal((await w.alice.sdk.status(p2.id)).stage, "binding", "nothing was committed");

    // The other side cannot be paid here.
    const carol = w.mk("carol@z.test", "ca@people.test");
    w.paymaster.account("ca@people.test", { can_be_paid: false });
    w.manager.connect("al@people.test");
    const p3 = await agreed(w, w.alice, carol);
    await assert.rejects(w.alice.sdk.commit(p3.id), refusedWith("payee_not_set_up"));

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
