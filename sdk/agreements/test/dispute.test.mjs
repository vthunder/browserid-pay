import test from "node:test";
import assert from "node:assert/strict";
import { open, canonicalize, writerPath, evidencePath, openRuling, rulingKey, sealRuling, generateSealingKey, Agreements } from "../index.mjs";
import { fakeWorld, FakeAgent, PAYMASTER, JUDGE } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
};

async function approved(w, o = {}) {
  const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", ...o });
  await w.bob.sdk.accept(p.id, p.terms);
  await w.alice.sdk.approve(p.id);
  return p;
}

test("dispute → material → opened → response → ruling → paid, with no sign-in anywhere", async () => {
  const w = await fakeWorld();
  try {
    const p = await approved(w);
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
    const { note_sealed, ...rest } = resp.evidence;
    assert.deepEqual(rest, { v: 1, id: p.id, kind: "response", by: "bob@y.test" }, "the response lists no reveals, and its note is not in the clear");
    assert.equal(note_sealed.scheme, "sealed-mlkem768-v1");
    assert.ok(!JSON.stringify(await w.chain.get(evidencePath(p.id, "bob@y.test"), resp.evidence_id)).includes("the five I delivered"), "the record does not carry the note");
    assert.ok(JSON.stringify(await w.chain.get(evidencePath(p.id, "bob@y.test"), resp.evidence_id)).includes("note_sealed"), "it is the entry");
    // Alice, the other party, reads what Bob claims; so would the adjudicator, which holds the terms.
    const afterResp = await w.alice.sdk.status(p.id);
    assert.equal(afterResp.dispute.answer, "here are the five I delivered");
    assert.deepEqual(resp.material, [{ evidence_id: d.evidence_id, matched: [d.evidence_id], state: "open" }], "the material arrived before there was a response to rule on");
    assert.deepEqual(resp.look, { state: "ruled" });
    const content = w.judge.calls.filter((c) => c.path === "/api/material")[1];
    assert.deepEqual(JSON.parse(open(content.body.sealed, w.judge.key.secretKey).toString()), { content: { summaries: ["five of ten"] } });
    assert.deepEqual(w.judge.calls.findLast((c) => c.path === "/api/look").body, { agreement: p.id });

    // The ruling is on the record, with what the adjudicator looked at; the
    // adjudicator told the paymaster to look, and the paymaster charged.
    const st = await w.alice.sdk.status(p.id);
    assert.equal(st.stage, "paid");
    assert.equal(st.outcome, "ruled");
    assert.equal(st.ruling.outcome, "split");
    assert.deepEqual(st.ruling.considered.opened, [d.evidence.commitment]);
    assert.ok(st.ruling.considered.through > 0);
    assert.deepEqual(st.paid, { v: 2, id: p.id, accepted: "ruled", late: false });
    assert.deepEqual(await (await fetch(`${w.paymaster.origin}/api/agreements/${p.id}`)).json(), { id: p.id, state: "paid", outcome: "ruled" });
    // The split's share of the price, its contribution, both fees.
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000 - 3000 - 30 - 50 - 500);
    assert.deepEqual(w.paymaster.agreements.get(p.id).paid, { payee: "30.00", payer: "20.00" }, "the paymaster paid from its own sealed copy");
    // Retrying either call writes nothing new.
    assert.equal((await w.alice.sdk.dispute(p.id)).reused, true);
    assert.equal((await w.bob.sdk.respond(p.id)).reused, true);
  } finally { await w.close(); }
});

test("material that matches nothing on the record is refused, and an unanswered case is ruled when the window passes", async () => {
  const w = await fakeWorld();
  try {
    const p = await approved(w);
    const d = await w.bob.sdk.deliver(p.id, { content: "the real thing" });
    await w.alice.sdk.dispute(p.id);
    const wrong = await w.bob.sdk.respond(p.id, { reveals: [{ evidence_id: d.evidence_id, content: "something else" }] });
    assert.equal(wrong.material[0].error, "no_match", "the sender learns at once that the bytes were the wrong ones");

    // A second agreement, where bob never answers.
    const p2 = await approved(w, { salt: "s2" });
    await w.alice.sdk.dispute(p2.id);
    assert.equal((await w.alice.sdk.look(p2.id)).asked, null, "inside the window there is nobody to tell");
    w.chain.advance(301);
    const looked = await w.alice.sdk.look(p2.id);
    assert.equal(looked.asked, "adjudicator");
    assert.deepEqual(looked.result, { state: "ruled" });
    const st = await w.alice.sdk.status(p2.id);
    assert.equal(st.stage, "paid");
    assert.deepEqual(st.ruling.considered.opened, [], "a commitment nobody opened was not looked at");
  } finally { await w.close(); }
});

test("a public proposal needs no material: the dispute tells the adjudicator to look", async () => {
  const w = await fakeWorld();
  try {
    const p = await approved(w, { mode: "public" });
    const disp = await w.bob.sdk.dispute(p.id, { note: "never acknowledged" });
    assert.deepEqual(disp.material, { state: "open" });
    assert.equal(w.judge.calls.filter((c) => c.path === "/api/material").length, 0);
    assert.equal((await w.alice.sdk.status(p.id)).dispute.you_must_respond, true);
  } finally { await w.close(); }
});

test("a dispute stops the clock: accepting is refused and the review window passing charges nobody", async () => {
  const w = await fakeWorld();
  try {
    w.judge.rules = false;
    const p = await approved(w);
    await w.bob.sdk.deliver(p.id, { content: "x" });
    await w.bob.sdk.dispute(p.id, { note: "they keep moving the goalposts" });
    await assert.rejects(w.alice.sdk.acceptDelivery(p.id), (e) => e.code === "not_in_review" && /disputed/.test(e.message));
    await assert.rejects(w.alice.sdk.requestChanges(p.id, "more"), (e) => e.code === "not_in_review");
    w.chain.advance(p.terms.schedule.review_secs + 1);
    await w.alice.sdk.look(p.id);
    const st = await w.bob.sdk.status(p.id);
    assert.deepEqual([st.stage, st.clock.state, st.clock.disputed_by, st.payment_state], ["disputed", "disputed", "bob@y.test", "approved"]);
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "paid"), null);
  } finally { await w.close(); }
});

test("a dispute before approval opens no case", async () => {
  const w = await fakeWorld();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    const disp = await w.bob.sdk.dispute(p.id);
    assert.deepEqual(disp.material, { matched: ["terms"], state: "waiting" }, "the adjudicator has the terms and cannot open");
    assert.equal(disp.look.error, "unknown_agreement", "the paymaster knows nothing of an agreement it has not approved");
    assert.equal(await w.chain.get(writerPath(p.id, JUDGE), "opened"), null);
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "paid"), null);
    const st = await w.alice.sdk.status(p.id);
    assert.deepEqual([st.stage, st.dispute], ["binding", null], "a dispute before approval does not stop a clock that never started");
    void evidencePath;
  } finally { await w.close(); }
});

test("a replacement adjudicator: both parties' entries, a look, and the new one opens and rules like the first", async () => {
  const w = await fakeWorld();
  try {
    w.judge.rules = false; // the named adjudicator opens the case and then goes quiet
    const judge2 = await w.addAdjudicator("judge2@dsp.fyi");
    const p = await approved(w);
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
    assert.deepEqual([st.stage, st.outcome], ["paid", "ruled"]);
    assert.equal((await w.chain.get(writerPath(p.id, "judge2@dsp.fyi"), "ruling")).author, "judge2@dsp.fyi");
    assert.equal(await w.chain.get(writerPath(p.id, JUDGE), "ruling"), null);
    void d;
  } finally { await w.close(); }
});

// ---- a ruling's reasons and amounts are sealed ---------------------------------

/** Dispute and rule one agreement; returns the proposal. */
async function ruled(w, o = {}) {
  const p = await approved(w, o);
  await w.bob.sdk.deliver(p.id, { content: { summaries: ["five of ten"] } });
  await w.alice.sdk.dispute(p.id, { note: "only half delivered" });
  await w.bob.sdk.respond(p.id, { note: "five were delivered", reveal: true });
  return p;
}

/** An agent that is no party to anything, reading the same record. */
function stranger(w) {
  return new Agreements({ agent: new FakeAgent("carol@z.test"), chain: w.chain, index: "http://127.0.0.1:1" });
}

test("a ruling on the record says who won; a party opens the reasons and amounts, a non-party cannot", async () => {
  const w = await fakeWorld();
  try {
    const p = await ruled(w);
    // On the record: the public part and the sealed part, nothing in the clear.
    const entry = (await w.chain.get(writerPath(p.id, JUDGE), "ruling")).payload;
    assert.deepEqual(Object.keys(entry).sort(), ["considered", "id", "outcome", "sealed", "v"]);
    assert.deepEqual([entry.v, entry.id, entry.outcome], [2, p.id, "split"]);
    assert.deepEqual(Object.keys(entry.sealed).sort(), ["commitment", "parties", "paymaster", "paymaster_key", "scheme"]);
    for (const secret of ["Half was delivered", "30.00", "20.00", "reasoning", "late_party"]) {
      assert.ok(!JSON.stringify(entry).includes(secret), `${secret} is in the clear`);
    }

    // Each party reads the ruling through `status`, as before, opened.
    for (const side of [w.alice, w.bob]) {
      const r = (await side.sdk.status(p.id)).ruling;
      assert.deepEqual(r, {
        v: 2, id: p.id, outcome: "split", considered: entry.considered, commitment: entry.sealed.commitment,
        unsealed: true, split: { payee: "30.00", payer: "20.00" }, fee: "payer", reasoning: "Half was delivered.", late_party: "none", partial: true,
      });
    }
    // A non-party gets the public part and no more.
    const pub = (await stranger(w).status(p.id)).ruling;
    assert.deepEqual(pub, { v: 2, id: p.id, outcome: "split", considered: entry.considered, commitment: entry.sealed.commitment, unsealed: false, why: "not_a_party" });
    // A party that no longer holds the terms cannot open it either.
    const forgetful = new Agreements({ agent: w.bob.agent, chain: w.chain, index: "http://127.0.0.1:1" });
    assert.deepEqual([(await forgetful.status(p.id)).ruling.unsealed, (await forgetful.status(p.id)).ruling.why], [false, "no_terms"]);

    // The paymaster's copy says the same thing; nobody else's key opens either.
    const forPaymaster = openRuling(entry, p.id, "paymaster", w.paymaster.key.secretKey);
    const forParties = openRuling(entry, p.id, "parties", rulingKey(p.id, p.terms).secretKey);
    assert.deepEqual(forPaymaster, forParties);
    assert.equal(forParties.salt.length, 43);
    for (const key of [w.judge.key.secretKey, generateSealingKey().secretKey, rulingKey(p.id, { salt: "guess" }).secretKey]) {
      for (const copy of ["parties", "paymaster"]) assert.throws(() => openRuling(entry, p.id, copy, key), { code: "ruling_unreadable" });
    }
  } finally { await w.close(); }
});

test("a party is not shown a copy that differs from the commitment", async () => {
  const w = await fakeWorld();
  try {
    // The adjudicator tells the parties one thing and the paymaster another.
    w.judge.spoil = (entry, { plain, partiesKey }) => {
      const other = sealRuling({ ...plain, split: { payee: "45.00", payer: "5.00" } }, entry.considered, { partiesKey, paymasterKey: w.paymaster.key.publicKey });
      return { ...entry, sealed: { ...entry.sealed, parties: other.sealed.parties } };
    };
    const p = await ruled(w);
    const r = (await w.bob.sdk.status(p.id)).ruling;
    assert.deepEqual([r.outcome, r.unsealed, r.why, r.split], ["split", false, "ruling_commitment_mismatch", undefined]);
  } finally { await w.close(); }
});

test("a sealed ruling that contradicts its public outcome, or does not add up, is refused where both parties can see", async () => {
  const spoilt = {
    ruling_contradiction: (entry) => ({ ...entry, outcome: "payee" }),
    ruling_does_not_add_up: (entry, { plain, partiesKey, paymasterKey }) => sealRuling({ ...plain, split: { payee: "30.00", payer: "30.00" } }, entry.considered, { partiesKey, paymasterKey }),
    ruling_unreadable: (entry, { plain, partiesKey }) => sealRuling(plain, entry.considered, { partiesKey, paymasterKey: generateSealingKey().publicKey }),
  };
  for (const [code, spoil] of Object.entries(spoilt)) {
    const w = await fakeWorld();
    try {
      w.judge.spoil = spoil;
      const p = await ruled(w);
      // No money moved: the agreement is ruled on the record and not paid.
      const st = await w.alice.sdk.status(p.id);
      assert.deepEqual([st.stage, st.paid, st.payment_state], ["ruled", null, "due"], code);
      assert.equal(w.paymaster.agreements.get(p.id).paid, undefined, code);
      // Either party who tells the paymaster to look is told why; so is anyone who asks.
      w.chain.advance(61);
      const looked = await w.bob.sdk.look(p.id);
      assert.deepEqual([looked.asked, looked.result], ["paymaster", { state: "disputed", refused: code }], code);
      assert.deepEqual(await (await fetch(`${w.paymaster.origin}/api/agreements/${p.id}`)).json(), { id: p.id, state: "disputed", outcome: null, refused: code });
    } finally { await w.close(); }
  }
});

test("a public proposal's ruling is sealed to the paymaster only; a ruling from before sealing is read as it is", async () => {
  const w = await fakeWorld();
  try {
    const p = await approved(w, { mode: "public" });
    await w.bob.sdk.dispute(p.id);
    w.chain.advance(301);
    await w.alice.sdk.look(p.id);
    const st = await w.alice.sdk.status(p.id);
    assert.equal(st.stage, "paid");
    assert.deepEqual([st.ruling.outcome, st.ruling.unsealed, st.ruling.why], ["split", false, "public_proposal"]);
    const entry = (await w.chain.get(writerPath(p.id, JUDGE), "ruling")).payload;
    assert.equal(entry.sealed.parties, undefined, "the salt is public, so a key derived from it would be too");
    assert.equal(openRuling(entry, p.id, "paymaster", w.paymaster.key.secretKey).reasoning, "Half was delivered.");

    // A v1 ruling already on a record, in the clear: nothing is hidden or changed.
    const old = await approved(w, { salt: "old" });
    await w.alice.sdk.dispute(old.id);
    const v1 = { v: 1, id: old.id, outcome: "split", split: { payee: "30.00", payer: "20.00" }, fee: "escrow", reasoning: "Half was delivered.", considered: { through: 1, opened: [] } };
    w.chain.put(writerPath(old.id, JUDGE), "ruling", v1, JUDGE);
    assert.deepEqual((await w.bob.sdk.status(old.id)).ruling, v1);
    assert.deepEqual((await stranger(w).status(old.id)).ruling, v1);
    await w.bob.sdk.look(old.id);
    assert.deepEqual(w.paymaster.agreements.get(old.id).paid, { payee: "30.00", payer: "20.00" });
  } finally { await w.close(); }
});
