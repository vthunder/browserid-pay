// The SDK on the Dulybound record (see record-world.mjs).
import test from "node:test";
import assert from "node:assert/strict";
import { isAgreementId, agreementId, writerPath } from "../index.mjs";
import { recordWorld, RECORD_DEV_BIN } from "./record-world.mjs";

const skip = RECORD_DEV_BIN ? false : "set RECORD_DEV_BIN to dulybound-record's record-dev";
const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
  evidence: "a delivery commitment plus the summaries sent off-chain",
};

test("on the record: propose → accept → approve → deliver → accept the delivery: paid", { skip }, async () => {
  const w = await recordWorld();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    assert.ok(isAgreementId(p.id), p.id);
    assert.equal(p.id, agreementId(p.proposal), "the id is the proposal's hash, as before");
    assert.deepEqual(w.alice.agent.cards, [[{ audience: w.dev.url, scopes: ["record:write"] }]], "one card, one scope");
    const onRecord = await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal");
    assert.equal(onRecord.author, "alice@x.test");
    assert.equal(onRecord.grantor, "al@people.test");
    assert.deepEqual(onRecord.payload, p.proposal);

    await w.bob.sdk.accept(p.id, p.terms);
    assert.equal((await w.bob.sdk.status(p.id)).stage, "binding");
    assert.deepEqual(await w.alice.sdk.approve(p.id), { state: "approved", held: false });
    await w.settled();
    assert.deepEqual(w.errors, []);
    assert.equal((await w.bob.sdk.status(p.id)).stage, "approved");

    const d = await w.bob.sdk.deliver(p.id, { content: "ten summaries" });
    assert.ok(d);
    await w.alice.sdk.acceptDelivery(p.id);
    await w.settled();
    assert.deepEqual(w.errors, []);
    // The paymaster pays when it next looks.
    let s;
    for (let i = 0; i < 20 && (s = await w.alice.sdk.status(p.id)).stage !== "paid"; i++) { await new Promise((r) => setTimeout(r, 150)); await w.settled(); }
    assert.equal(s.stage, "paid", JSON.stringify(w.errors) + JSON.stringify(s).slice(0, 300));
    assert.deepEqual(w.errors, []);
  } finally { await w.close(); }
});

test("on the record: changes asked for, a second delivery, then a dispute and a ruling", { skip }, async () => {
  const w = await recordWorld();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    await w.alice.sdk.approve(p.id);
    await w.bob.sdk.deliver(p.id, { content: "five summaries" });
    await w.alice.sdk.requestChanges(p.id, "ten were agreed");
    await w.bob.sdk.deliver(p.id, { content: "ten summaries" });
    await w.alice.sdk.dispute(p.id, { note: "still five" });
    await w.settled();
    assert.deepEqual(w.errors, []);
    const s = await w.bob.sdk.status(p.id);
    assert.equal(s.stage, "disputed", JSON.stringify(s).slice(0, 400));
    // What the record refuses, the SDK reports under the record's rule.
    await assert.rejects(w.bob.sdk.deliver(p.id, { content: "again" }), (e) => { assert.ok(e.code, String(e)); return true; });
    // Bob answers; the adjudicator rules; the paymaster carries the ruling out.
    await w.bob.sdk.respond(p.id, { note: "ten were sent the second time", reveal: true });
    let st;
    for (let i = 0; i < 30 && (st = await w.alice.sdk.status(p.id)).stage !== "paid"; i++) { await new Promise((r) => setTimeout(r, 150)); await w.settled(); }
    assert.deepEqual([st.stage, st.outcome], ["paid", "ruled"], JSON.stringify(w.errors) + JSON.stringify(st).slice(0, 300));
    assert.deepEqual(w.errors, []);
  } finally { await w.close(); }
});
