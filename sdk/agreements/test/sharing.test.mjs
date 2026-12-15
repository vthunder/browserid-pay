import test from "node:test";
import assert from "node:assert/strict";
import { fakeWorld } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
};

// Each agent signs in to its manager as itself once, as one a manager has
// connected holds a sign-in there; sharing never asks a person for one.
async function signedIn(w) {
  for (const who of [w.alice, w.bob]) await who.sdk.getListing().catch(() => {});
}

test("the terms and what is delivered go to the manager when the person lets it, and nothing otherwise", async () => {
  const w = await fakeWorld();
  try {
    // Without a sign-in at the manager nothing is asked and nothing is sent.
    const p0 = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    const toManager = w.alice.agent.cards.flat().filter((c) => c.audience === w.manager.origin);
    assert.deepEqual([toManager.length, w.manager.sharing.shared.length], [0, 0], "no sign-in at the manager was asked for");

    await signedIn(w);
    // Sharing off: nothing goes.
    await w.bob.sdk.accept(p0.id, p0.terms);
    assert.equal(w.manager.sharing.shared.length, 0);

    // Sharing on (the manager's answer is kept a while: a fresh world's SDKs ask again).
    w.manager.sharing.share = true;
    const w2 = await fakeWorld();
    try {
      w2.manager.sharing.share = true;
      await signedIn(w2);
      const p = await w2.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
      await w2.bob.sdk.accept(p.id, p.terms);
      const shared = w2.manager.sharing.shared;
      assert.deepEqual(shared.map((s) => [s.agent, s.agreement, s.terms?.salt]), [
        ["alice@x.test", p.id, p.terms.salt],
        ["bob@y.test", p.id, p.terms.salt],
      ], "both sides send the full terms, salt included");
      assert.equal(shared[0].terms.title, TERMS.title);
      await w2.bob.sdk.deliver(p.id, { content: "ten summaries" });
      const sent = shared.at(-1);
      assert.equal(sent.agent, "bob@y.test");
      assert.equal(sent.deliveries[0].content, "ten summaries");
      assert.match(sent.deliveries[0].evidence, /^ev_/);
      // Sent once: accepting twice would not send the terms again.
      assert.deepEqual(await w2.bob.sdk.shareWithManager(p.id, { terms: p.terms }, "terms"), { shared: true, repeat: true });
      // A public delivery is on the record already: not sent.
      const n = shared.length;
      await w2.bob.sdk.deliver(p.id, { content: "public notes", public: true });
      assert.equal(shared.length, n);
    } finally { await w2.close(); }
  } finally { await w.close(); }
});

test("a person who turns sharing off is heard at once", async () => {
  const w = await fakeWorld();
  try {
    w.manager.sharing.share = true;
    await signedIn(w);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    w.manager.sharing.share = false;
    // Alice's SDK still thinks it may: the manager refuses, and she stops asking.
    const r = await w.alice.sdk.shareWithManager(p.id, { deliveries: [{ evidence: "ev_x", content: "x" }] });
    assert.deepEqual(r, { shared: false, why: "sharing_off" });
    assert.deepEqual(await w.alice.sdk.shareWithManager(p.id, { terms: p.terms }), { shared: false, why: "not_shared" });
  } finally { await w.close(); }
});

test("the setting is asked once per deal, and both sides of a dispute go to the manager", async () => {
  const w = await fakeWorld();
  try {
    w.manager.sharing.share = true;
    await signedIn(w);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    await w.alice.sdk.approve(p.id); // a dispute counts once the deal is approved
    await w.bob.sdk.deliver(p.id, { content: "five summaries" });
    const asked = () => w.manager.sharing.asked;
    const before = asked();
    await w.alice.sdk.dispute(p.id, { note: "only five of ten" });
    await w.bob.sdk.deliver(p.id, { content: "five more", note: "the rest" });
    assert.equal(asked(), before, "no new question for a deal each side has asked about");
    const statements = w.manager.sharing.shared.filter((s) => s.statements).map((s) => [s.agent, s.statements[0].plain.note]);
    assert.deepEqual(statements, [["alice@x.test", "only five of ten"], ["bob@y.test", "the rest"]]);
    // Bob reads Alice's claim, and shares it too (his person may see it even if hers does not).
    const st = await w.bob.sdk.status(p.id);
    assert.equal(st.dispute.claim, "only five of ten");
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(w.manager.sharing.shared.some((s) => s.agent === "bob@y.test" && s.statements?.[0].plain.note === "only five of ten"));
    // A new deal is asked about afresh.
    await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" }).then((q) => w.alice.sdk.shareWithManager(q.id, { terms: q.terms }));
    assert.ok(asked() > before);
  } finally { await w.close(); }
});
