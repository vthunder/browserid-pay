import test from "node:test";
import assert from "node:assert/strict";
import { open, canonicalize, writerPath, evidencePath } from "../index.mjs";
import { fakeWorld, PAYMASTER, JUDGE } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries", deadline_at: 1_900_000_000 }],
  price: { amount: "50.00", currency: "USD" },
};

async function committed(w, o = {}) {
  const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", ...o });
  await w.bob.sdk.accept(p.id, p.terms);
  await w.alice.sdk.commit(p.id);
  return p;
}

test("dispute → material → opened → response → ruling → settled, with no sign-in anywhere", async () => {
  const w = await fakeWorld();
  try {
    const p = await committed(w);
    const d = await w.bob.sdk.deliver(p.id, { content: { summaries: ["five of ten"] } });
    const cards = w.alice.agent.cards.length;

    // Alice disputes: the entry, the sealed terms to the adjudicator, a look at the paymaster.
    const disp = await w.alice.sdk.dispute(p.id, { note: "only half delivered" });
    assert.equal(w.alice.agent.cards.length, cards, "a dispute asks alice's person for nothing");
    assert.deepEqual(disp.material, { matched: ["terms"], state: "open" });
    assert.deepEqual(disp.look, { state: "disputed" });
    const sent = w.judge.calls.find((c) => c.path === "/api/material");
    assert.deepEqual(Object.keys(sent.body).sort(), ["agreement", "sealed"], "no presentation goes to the adjudicator");
    assert.equal(sent.body.agreement, p.id);
    assert.equal(open(sent.body.sealed, w.judge.key.secretKey).toString(), canonicalize({ terms: p.terms }), "the sealed plaintext is { terms }");
    assert.equal((await w.chain.get(writerPath(p.id, JUDGE), "opened")).author, JUDGE);

    // Bob reads the case off the record: who disputed, and how long he has.
    const stB = await w.bob.sdk.status(p.id);
    assert.equal(stB.stage, "disputed");
    assert.deepEqual(stB.opened, { v: 1, id: p.id, window_secs: 300 });
    const openedAt = (await w.chain.get(writerPath(p.id, JUDGE), "opened")).time;
    assert.equal(stB.dispute.respond_by, openedAt + 300, "the deadline is the opened entry's own time plus its window");
    assert.deepEqual([stB.dispute.disputed_by, stB.dispute.against, stB.dispute.you_must_respond], ["alice@x.test", "bob@y.test", true]);
    assert.equal((await w.alice.sdk.status(p.id)).dispute.you_must_respond, false);
    assert.equal(stB.ruling, null, "no ruling before bob's response");

    // Bob answers: each opened delivery as material, THEN the response entry
    // (a confirmed response lets the adjudicator rule), then a look.
    const resp = await w.bob.sdk.respond(p.id, { note: "here are the five I delivered", reveal: true });
    assert.deepEqual(resp.evidence, { v: 1, id: p.id, kind: "response", by: "bob@y.test", note: "here are the five I delivered" }, "the response lists no reveals");
    assert.deepEqual(resp.material, [{ evidence_id: d.evidence_id, matched: [d.evidence_id], state: "open" }], "the material arrived before there was a response to rule on");
    assert.deepEqual(resp.look, { state: "ruled" });
    const content = w.judge.calls.filter((c) => c.path === "/api/material")[1];
    assert.deepEqual(JSON.parse(open(content.body.sealed, w.judge.key.secretKey).toString()), { content: { summaries: ["five of ten"] } });
    assert.deepEqual(w.judge.calls.findLast((c) => c.path === "/api/look").body, { agreement: p.id });

    // The ruling is on the record, with what the adjudicator looked at; the
    // adjudicator told the paymaster to look, and the paymaster settled.
    const st = await w.alice.sdk.status(p.id);
    assert.equal(st.stage, "settled");
    assert.equal(st.outcome, "ruled");
    assert.equal(st.ruling.outcome, "split");
    assert.deepEqual(st.ruling.considered.opened, [d.evidence.commitment]);
    assert.ok(st.ruling.considered.through > 0);
    assert.deepEqual(st.settled, { v: 1, id: p.id, outcome: "ruled" });
    assert.deepEqual(await (await fetch(`${w.paymaster.origin}/api/agreements/${p.id}`)).json(), { id: p.id, state: "settled", outcome: "ruled" });
    // Retrying either call writes nothing new.
    assert.equal((await w.alice.sdk.dispute(p.id)).reused, true);
    assert.equal((await w.bob.sdk.respond(p.id)).reused, true);
  } finally { await w.close(); }
});

test("material that matches nothing on the record is refused, and an unanswered case is ruled when the window passes", async () => {
  const w = await fakeWorld();
  try {
    const p = await committed(w);
    const d = await w.bob.sdk.deliver(p.id, { content: "the real thing" });
    await w.alice.sdk.dispute(p.id);
    const wrong = await w.bob.sdk.respond(p.id, { reveals: [{ evidence_id: d.evidence_id, content: "something else" }] });
    assert.equal(wrong.material[0].error, "no_match", "the sender learns at once that the bytes were the wrong ones");

    // A second agreement, where bob never answers.
    const p2 = await committed(w, { salt: "s2" });
    await w.alice.sdk.dispute(p2.id);
    assert.equal((await w.alice.sdk.look(p2.id)).asked, null, "inside the window there is nobody to tell");
    w.chain.advance(301);
    const looked = await w.alice.sdk.look(p2.id);
    assert.equal(looked.asked, "adjudicator");
    assert.deepEqual(looked.result, { state: "ruled" });
    const st = await w.alice.sdk.status(p2.id);
    assert.equal(st.stage, "settled");
    assert.deepEqual(st.ruling.considered.opened, [], "a commitment nobody opened was not looked at");
  } finally { await w.close(); }
});

test("a public proposal needs no material: the dispute tells the adjudicator to look", async () => {
  const w = await fakeWorld();
  try {
    const p = await committed(w, { mode: "public" });
    const disp = await w.bob.sdk.dispute(p.id, { note: "never acknowledged" });
    assert.deepEqual(disp.material, { state: "open" });
    assert.equal(w.judge.calls.filter((c) => c.path === "/api/material").length, 0);
    assert.equal((await w.alice.sdk.status(p.id)).dispute.you_must_respond, true);
  } finally { await w.close(); }
});

test("an acknowledgement after a dispute still settles as acknowledged", async () => {
  const w = await fakeWorld();
  try {
    const p = await committed(w);
    await w.bob.sdk.deliver(p.id, { content: "x" });
    await w.bob.sdk.dispute(p.id, { note: "no answer" });
    const s = await w.alice.sdk.settle(p.id);
    assert.deepEqual(s.look, { state: "settled" });
    const st = await w.bob.sdk.status(p.id);
    assert.deepEqual([st.stage, st.outcome], ["settled", "acknowledged"]);
  } finally { await w.close(); }
});

test("a dispute with no money committed opens no case", async () => {
  const w = await fakeWorld();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    const disp = await w.bob.sdk.dispute(p.id);
    assert.deepEqual(disp.material, { matched: ["terms"], state: "waiting" }, "the adjudicator has the terms and cannot open");
    assert.equal(disp.look.error, "unknown_agreement", "the paymaster knows nothing of an agreement it has not committed");
    assert.equal(await w.chain.get(writerPath(p.id, JUDGE), "opened"), null);
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "settled"), null);
    void evidencePath;
  } finally { await w.close(); }
});

test("a replacement adjudicator: both parties' entries, a look, and the new one opens and rules like the first", async () => {
  const w = await fakeWorld();
  try {
    w.judge.rules = false; // the named adjudicator opens the case and then goes quiet
    const judge2 = await w.addAdjudicator("judge2@dsp.fyi");
    const p = await committed(w);
    const d = await w.bob.sdk.deliver(p.id, { content: "the work" });
    await w.alice.sdk.dispute(p.id);
    await w.bob.sdk.respond(p.id, { reveal: true });
    let st = await w.alice.sdk.status(p.id);
    assert.equal(st.stage, "disputed");
    const disputeAt = (await w.chain.get(evidencePath(p.id, "alice@x.test"), st.evidence.find((e) => e.kind === "dispute").id)).time;
    assert.equal(st.dispute.replace_adjudicator_from, disputeAt + w.paymaster.listing.ruling_window_secs);

    // Before the ruling window has passed, naming a replacement changes nothing.
    await w.alice.sdk.replaceAdjudicator(p.id, "judge2@dsp.fyi");
    await w.bob.sdk.replaceAdjudicator(p.id, "judge2@dsp.fyi");
    st = await w.bob.sdk.status(p.id);
    assert.equal(st.adjudicator, JUDGE);
    assert.equal(st.dispute.replacement, "judge2@dsp.fyi");

    // After it, a look is all the paymaster needs: it records the change.
    w.chain.advance(w.paymaster.listing.ruling_window_secs);
    const looked = await w.alice.sdk.look(p.id);
    assert.equal(looked.asked, "paymaster");
    assert.deepEqual((await w.chain.get(writerPath(p.id, PAYMASTER), "adjudicator")).payload, { v: 1, id: p.id, from: JUDGE, to: "judge2@dsp.fyi" });
    st = await w.alice.sdk.status(p.id);
    assert.equal(st.adjudicator, "judge2@dsp.fyi", "the agreement now names the replacement");
    assert.equal(st.opened, null, "the first adjudicator's opened entry no longer counts");

    // The replacement is sent the terms the same way, opens, and rules on the
    // response already on the record once the delivery is opened to it.
    const again = await w.alice.sdk.look(p.id);
    assert.equal(again.asked, "adjudicator");
    assert.deepEqual(again.result.matched, ["terms"]);
    assert.equal(judge2.calls.filter((c) => c.path === "/api/material").length, 1);
    await w.bob.sdk.respond(p.id, { reveal: true });
    st = await w.bob.sdk.status(p.id);
    assert.deepEqual([st.stage, st.outcome], ["settled", "ruled"]);
    assert.equal((await w.chain.get(writerPath(p.id, "judge2@dsp.fyi"), "ruling")).author, "judge2@dsp.fyi");
    assert.equal(await w.chain.get(writerPath(p.id, JUDGE), "ruling"), null);
    void d;
  } finally { await w.close(); }
});
