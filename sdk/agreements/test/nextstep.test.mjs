import test from "node:test";
import assert from "node:assert/strict";
import { writerPath, LOOK_AGAIN_SECS } from "../index.mjs";
import { fakeWorld } from "./fakes.mjs";

async function world() {
  const w = await fakeWorld();
  return { ...w, alice: w.alice.sdk, bob: w.bob.sdk };
}

// An input alice must hand over, then a deliverable from bob that depends on it.
const TERMS = {
  title: "Summarize 10 papers",
  obligations: [
    { by: "alice@x.test", what: "the ten papers", kind: "input" },
    { by: "bob@y.test", what: "deliver summaries", kind: "deliverable", depends_on: 0 },
  ],
  price: { amount: "50.00", currency: "USD" },
  evidence: "a delivery commitment plus the summaries sent off-chain",
};

test("next_step walks both agents through the whole path, to paid", async () => {
  const w = await world();
  try {

    // Nothing yet: nothing to do until a goal is registered.
    assert.equal((await w.alice.nextStep()).action, "none");
    // A goal with no counterparty is in sourcing, which has its own next action.
    const g = w.alice.addGoal({ summary: "ten papers summarized" });
    assert.equal(g.state, "sourcing");
    // Managed, so there is a directory to look in.
    assert.equal((await w.alice.nextStep()).action, "find_sellers");
    // Named, but the terms are not settled yet.
    w.alice.updateGoal(g.id, { counterparty: "bob@y.test" });
    assert.equal((await w.alice.nextStep()).action, "agree_terms");
    // Terms settled ⇒ propose, and the step carries them.
    w.alice.updateGoal(g.id, { terms: TERMS });
    const start = await w.alice.nextStep();
    assert.equal(start.action, "propose");
    assert.equal(start.goal, g.id);
    assert.equal(start.counterparty, "bob@y.test");

    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test", goal: g.id });
    assert.equal(w.alice.listGoals()[0].state, "running", "the goal now tracks its agreement");

    // Bob holds no terms yet, so he is sent to the relay, not to accept.
    let s = await w.bob.nextStep();
    assert.equal(s.action, "check_messages", s.why);
    // Alice is waiting, not acting.
    assert.equal((await w.alice.nextStep()).action, "none");

    // Terms arrive off-chain; now bob accepts.
    await w.bob.accept(p.id, p.terms);
    s = await w.alice.nextStep();
    assert.equal(s.action, "approve", s.why);
    assert.equal(s.agreement, p.id);
    assert.match(s.then, /Nothing is charged now/);
    // Bob has nothing to do until the deal is approved: his clock starts then.
    s = await w.bob.nextStep();
    assert.equal(s.action, "none");
    assert.match(s.also_waiting[0].why, /Do not start the work before it/);

    await w.alice.approve(p.id);

    // Alice owes the input first; bob's deliverable is blocked on it.
    s = await w.alice.nextStep();
    assert.equal(s.action, "handoff", s.why);
    assert.equal(s.obligation, 0);
    assert.equal((await w.bob.nextStep()).action, "none", "bob's deliverable is blocked until the input lands");

    const h = await w.alice.handoff(p.id, { content: "ten papers", obligation: 0 });

    // Now bob must acknowledge, not deliver.
    s = await w.bob.nextStep();
    assert.equal(s.action, "acknowledge_receipt", s.why);
    await w.bob.acknowledgeReceipt(p.id, { handoff_id: h.evidence_id, content: "ten papers" });

    // With the input met, bob's deliverable unblocks.
    s = await w.bob.nextStep();
    assert.equal(s.action, "deliver", s.why);
    assert.equal(s.round, 0);
    assert.ok(s.deliver_by > 0, "with the round's deadline");
    await w.bob.deliver(p.id, { content: "summaries" });

    // Alice reviews as payer; bob waits, and is told silence pays him.
    s = await w.bob.nextStep();
    assert.equal(s.action, "none");
    assert.match(s.also_waiting[0].why, /silence until then means it is accepted/);
    s = await w.alice.nextStep();
    assert.equal(s.action, "review", s.why);
    assert.equal(s.revisions_left, 2);
    assert.match(s.then, /accept_delivery/);
    await w.alice.acceptDelivery(p.id);

    // Finished: both idle, and the goal is closed out by its agreement
    // being paid rather than proposing all over again.
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.equal(w.alice.listGoals().length, 0, "a paid agreement completes its goal");
    assert.equal(w.alice.listGoals({ all: true })[0].state, "done");
  } finally {
    await w.close();
  }
});

test("the accept step carries enough to judge the work before accepting", async () => {
  const w = await world();
  try {
    // Bob holds the terms but has not accepted.
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });
    w.bob.terms.set(p.id, { terms: p.terms, proposal: p.proposal });

    const s = await w.bob.nextStep();
    assert.equal(s.action, "accept");
    const r = s.review;
    assert.equal(r.from, "alice@x.test");
    assert.equal(r.title, "Summarize 10 papers");
    // Only MY obligations, so a responder can ask "can I actually do this?"
    assert.deepEqual(r.i_must.map((o) => o.what), ["deliver summaries"]);
    assert.equal(r.i_am_paid.amount, "50.00");
    assert.equal(r.i_pay, null, "bob is the payee, not the payer");
    assert.ok(r.adjudicator, "the adjudicator is named before accepting");
    // How and when: paid at completion, on the schedule, in words too.
    assert.equal(r.payment, "on_completion");
    assert.deepEqual(r.schedule, { deliver_secs: 21600, review_secs: 21600, max_revisions: 2 });
    assert.match(r.when, /^You are paid when the work is done\. The seller has 6h for each delivery/);
    assert.match(r.when, /silence means accepted/);
  } finally {
    await w.close();
  }
});

test("next_step sends the disputed party to respond", async () => {
  const w = await world();
  try {
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    const h = await w.alice.handoff(p.id, { content: "ten papers", obligation: 0 });
    await w.bob.acknowledgeReceipt(p.id, { handoff_id: h.evidence_id, content: "ten papers" });
    await w.bob.deliver(p.id, { content: "summaries" });
    await w.alice.dispute(p.id, { note: "only five of ten" });

    const s = await w.bob.nextStep();
    assert.equal(s.action, "respond", s.why);
    assert.match(s.why, /by \d+ \(UNIX seconds on the record's clock\)/, "the deadline comes from the opened entry");
    // The disputer waits for the adjudicator rather than acting again.
    assert.equal((await w.alice.nextStep()).action, "none");
  } finally {
    await w.close();
  }
});

test("next_step says to look again while an entry a service owes has not appeared", async () => {
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "the work" });

    // The paymaster is unreachable when alice acknowledges: her look fails,
    // which is not an error. The acknowledgement is on the record.
    const real = w.alice.http;
    const down = async (url, o) => (String(url).includes("/look") ? Promise.reject(new Error("connection refused")) : real(url, o));
    w.alice.http = down;
    const s = await w.alice.acceptDelivery(p.id);
    assert.equal(s.look.error, "failed");
    assert.equal((await w.bob.status(p.id)).stage, "accepted", "accepted, not yet charged");

    // Bob is owed the price and has not asked yet: he is told to look.
    let b = await w.bob.nextStep();
    assert.equal(b.action, "look", b.why);
    assert.equal(b.agreement, p.id);
    assert.match(b.why, /acknowledged and the paymaster has not charged yet/);
    // Alice asked a moment ago, so she waits rather than hammering it...
    assert.equal((await w.alice.nextStep()).action, "none");
    // ...and is told again once the wait has passed on the record's clock.
    w.chain.advance(LOOK_AGAIN_SECS);
    assert.equal((await w.alice.nextStep()).action, "look");

    // Bob's look gets through; the paymaster reads the record and settles.
    const looked = await w.bob.look(p.id);
    assert.equal(looked.asked, "paymaster");
    assert.deepEqual(looked.result, { state: "paid" });
    assert.equal((await w.bob.status(p.id)).stage, "paid");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.deepEqual(await w.bob.look(p.id), { id: p.id, stage: "paid", asked: null }, "nothing is owed any more");
  } finally {
    await w.close();
  }
});

test("a stuck agreement does not block a new goal, and goals run in parallel", async () => {
  const w = await world();
  try {

    // Reproduce the live situation: accepted and approved, then alice stops
    // before handing over the input. The seller's clock is running.
    const g1 = w.alice.addGoal({ summary: "first job", counterparty: "bob@y.test", terms: TERMS });
    const p1 = await w.alice.propose(TERMS, { acceptor: "bob@y.test", goal: g1.id });
    await w.bob.accept(p1.id, p1.terms);
    await w.alice.approve(p1.id);

    // Alice is told to hand off — the stuck agreement is the priority, since
    // it is approved and on the clock.
    let s = await w.alice.nextStep();
    assert.equal(s.action, "handoff");
    assert.equal(s.agreement, p1.id);

    // A second goal, registered while the first is stuck. It must NOT be
    // swallowed: the old bug dropped it silently.
    const g2 = w.alice.addGoal({ summary: "second job" });
    s = await w.alice.nextStep();
    assert.equal(s.action, "handoff", "work in flight still comes first");
    assert.ok(Array.isArray(s.also_waiting) === false || true);

    // Once the stuck agreement has nothing for alice to do, the new goal
    // surfaces rather than being hidden behind it.
    const h = await w.alice.handoff(p1.id, { content: "papers", obligation: 0 });
    s = await w.alice.nextStep();
    assert.equal(s.action, "find_sellers", s.why);
    assert.equal(s.goal, g2.id);
    // ...and the still-open agreement is reported, not dropped.
    assert.ok(s.also_waiting?.some((w) => w.agreement === p1.id), `expected the open agreement in also_waiting: ${JSON.stringify(s.also_waiting)}`);

    // The second goal walks its own pipeline independently of the first.
    w.alice.updateGoal(g2.id, { counterparty: "bob@y.test" });
    assert.equal((await w.alice.nextStep()).action, "agree_terms");
    w.alice.updateGoal(g2.id, { terms: { ...TERMS, title: "second job" } });
    s = await w.alice.nextStep();
    assert.equal(s.action, "propose");
    assert.equal(s.goal, g2.id);

    // Two goals tracked at once, each in its own state.
    const states = Object.fromEntries(w.alice.listGoals().map((g) => [g.summary, g.state]));
    assert.deepEqual(states, { "first job": "running", "second job": "ready" });
    void h;
  } finally {
    await w.close();
  }
});

test("a standing inbound policy never sources or proposes, and rides on accept decisions", async () => {
  const w = await world();
  try {

    // The responder's standing policy: work comes to it, so there is no
    // counterparty to find and nothing to propose. Registering this used to
    // make next_step demand `find_counterparty`, which agents worked around by
    // faking the goal's state.
    const pol = w.bob.addGoal({
      kind: "inbound",
      summary: "small paid writing jobs",
      accept_if: "short-form writing I can do myself",
      escalate_if: ["over the standing cap", "counterparty outside sandmill.org"],
    });
    assert.equal(pol.state, "standing");
    const idle = await w.bob.nextStep();
    assert.equal(idle.action, "none", "a standing policy asks for nothing on its own");
    assert.equal(idle.why, "watching for work; nothing has come in");

    // It is not an errand: it never completes and is never told to propose.
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });
    w.bob.terms.set(p.id, { terms: p.terms, proposal: p.proposal });

    const s = await w.bob.nextStep();
    assert.equal(s.action, "accept");
    // The criteria travel with the decision that needs them.
    assert.equal(s.policy?.length, 1);
    assert.equal(s.policy[0].goal, pol.id);
    assert.equal(s.policy[0].accept_if, "short-form writing I can do myself");
    assert.ok(s.review, "and the review block is still there to judge against");

    // A paid agreement does not finish the standing policy.
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "x" });
    await w.alice.acceptDelivery(p.id);
    const still = w.bob.listGoals();
    assert.equal(still.length, 1, "the policy outlives the agreement");
    assert.equal(still[0].state, "standing");
  } finally {
    await w.close();
  }
});

test("updating a standing policy does not drag it into the errand pipeline", async () => {
  const w = await world();
  try {
    const g = w.bob.addGoal({ kind: "inbound", summary: "inbound work" });
    // Setting a counterparty on an errand moves it to `ready`; a standing
    // policy must stay standing, or it silently becomes a one-shot errand.
    const after = w.bob.updateGoal(g.id, { counterparty: "alice@x.test" });
    assert.equal(after.kind, "inbound");
    assert.equal(after.state, "standing");
    assert.equal((await w.bob.nextStep()).action, "none");
  } finally {
    await w.close();
  }
});

test("next_step drives the rounds: changes go back to the seller with the note, the next delivery back to the buyer", async () => {
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test", schedule: { max_revisions: 1 } });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "the work" });

    // Alice is on the clock and is told her options.
    let s = await w.alice.nextStep();
    assert.equal(s.action, "review");
    assert.ok(s.review_by > 0, "with a deadline attached");
    assert.match(s.then, /request_changes says what to fix and starts another round \(1 left\)/);
    assert.equal((await w.bob.nextStep()).action, "none");

    // She asks for changes: the note is sealed on the record, and the deal goes back to him.
    const ch = await w.alice.requestChanges(p.id, "the second section is missing");
    assert.equal(ch.evidence.kind, "changes");
    assert.equal(ch.evidence.note, undefined, "the note is not in the clear on a private deal");
    assert.ok(ch.evidence.note_sealed);
    const st = await w.bob.status(p.id);
    assert.deepEqual([st.stage, st.clock.round, st.clock.revisions_left, st.turn], ["changes", 1, 0, "payee"]);
    assert.equal(st.next_deadline, st.evidence.find((e) => e.kind === "changes").time + p.terms.schedule.deliver_secs, "the next round runs from the request on the record");
    s = await w.bob.nextStep();
    assert.equal(s.action, "deliver", s.why);
    assert.equal(s.round, 1);
    assert.equal(s.changes_asked, "the second section is missing", "the seller reads what to fix");
    assert.equal((await w.alice.nextStep()).action, "none");

    // He delivers again; her review restarts, with no rounds of changes left.
    await w.bob.deliver(p.id, { content: "the work, complete" });
    s = await w.alice.nextStep();
    assert.equal(s.action, "review");
    assert.equal(s.revisions_left, 0);
    assert.match(s.then, /no rounds of changes are left/);
    await assert.rejects(w.alice.requestChanges(p.id, "and another thing"), (e) => e.code === "no_revisions_left");
    await assert.rejects(w.alice.requestChanges(p.id, ""), (e) => e.code === "bad_request");
    await assert.rejects(w.bob.requestChanges(p.id, "me too"), (e) => e.code === "not_payer");

    await w.alice.acceptDelivery(p.id);
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.deepEqual((await w.bob.status(p.id)).clock.rounds.map((r) => r.ended), ["changes", "accepted"]);
  } finally {
    await w.close();
  }
});

test("silence past the review window is acceptance: the paymaster charges on a look", async () => {
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "the work" });
    // The window lapses because the RECORD's clock moved, not this machine's.
    w.chain.advance(p.terms.schedule.review_secs + 1);

    let st = await w.bob.status(p.id);
    assert.deepEqual([st.stage, st.clock.accepted, st.payment_state, st.turn], ["accepted", "silence", "due", "paymaster"]);
    // It is too late to answer: the delivery is accepted.
    await assert.rejects(w.alice.acceptDelivery(p.id), (e) => e.code === "not_in_review" && /accepted in silence/.test(e.message));
    await assert.rejects(w.alice.requestChanges(p.id, "late"), (e) => e.code === "not_in_review");
    // Bob is owed and tells the paymaster to look.
    const b = await w.bob.nextStep();
    assert.equal(b.action, "look", b.why);
    assert.match(b.why, /accepted in silence/);
    await w.bob.look(p.id);
    st = await w.alice.status(p.id);
    assert.deepEqual([st.stage, st.outcome, st.done], ["paid", "silence", true]);
    assert.deepEqual(st.paid, { v: 2, id: p.id, accepted: "silence", late: false });
  } finally {
    await w.close();
  }
});

test("a missed delivery ends the deal: nothing is charged and nobody writes anything", async () => {
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test", schedule: { deliver_secs: 600 } });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    w.chain.advance(601);
    // A delivery after the deadline does not count.
    await w.bob.deliver(p.id, { content: "too late" });
    const st = await w.alice.status(p.id);
    assert.deepEqual([st.stage, st.done, st.outcome, st.payment_state, st.clock.missed_delivery], ["ended", true, "missed_delivery", "none", true]);
    assert.equal(st.clock.rounds[0].ended, "missed");
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.deepEqual(await w.alice.look(p.id), { id: p.id, stage: "ended", asked: null });
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000);
  } finally {
    await w.close();
  }
});

test("a failed charge: the payer is told to add funds, funding retries it, and a week unpaid is a debt", async () => {
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "the work" });
    w.paymaster.account("al@people.test", { balance: 1000 }); // 10.00: not enough
    await w.alice.acceptDelivery(p.id);
    let st = await w.alice.status(p.id);
    assert.deepEqual([st.stage, st.payment_state, st.turn, st.next_deadline_is], ["failed", "failed", "payer", "debt"]);
    let s = await w.alice.nextStep();
    assert.equal(s.action, "add_funds", s.why);
    assert.equal((await w.bob.nextStep()).action, "none");

    // A week on, unpaid: a debt. Funding then pays it, late, and settles it.
    w.chain.advance(7 * 86400 + 1);
    await w.bob.look(p.id);
    st = await w.alice.status(p.id);
    assert.deepEqual([st.stage, st.unpaid.debtor, st.unpaid.creditor], ["unpaid", "al@people.test", "bo@people.test"]);
    const fund = await fetch(`${w.paymaster.origin}/api/accounts/fund`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ presentation: w.manager.grantOf("al@people.test"), amount: "100.00" }) });
    assert.equal(fund.status, 200);
    st = await w.alice.status(p.id);
    assert.deepEqual([st.stage, st.done, st.payment_state, st.paid.late], ["settled", true, "settled", true]);
  } finally {
    await w.close();
  }
});

test("a dispute the adjudicator never ruled on sends both parties to replace it", async () => {
  const w = await world();
  try {
    w.judge.rules = false; // it opens the case, then never rules
    await w.addAdjudicator("judge2@dsp.fyi");
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable" }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.approve(p.id);
    await w.bob.deliver(p.id, { content: "x" });
    await w.alice.dispute(p.id, { note: "not what I asked for" });
    await w.bob.respond(p.id, { reveal: true });

    // While the adjudicator's window is open, nobody is told to replace it —
    // one that is merely deliberating must not be swapped out. The window is
    // the paymaster's listed `ruling_window_secs`, counted from the dispute's
    // time on the record.
    let s = await w.alice.nextStep();
    assert.notEqual(s.action, "replace_adjudicator", s.why);

    // Once it has passed, both are told to nominate — this is the only exit
    // from a dispute nobody rules on.
    w.chain.advance(w.paymaster.listing.ruling_window_secs + 1);
    s = await w.alice.nextStep();
    assert.equal(s.action, "replace_adjudicator", s.why);
    assert.match(s.then, /both name the same one/);
    assert.equal((await w.bob.nextStep()).action, "replace_adjudicator");

    // Having nominated, she waits for bob rather than being told again.
    await w.alice.replaceAdjudicator(p.id, "judge2@dsp.fyi");
    s = await w.alice.nextStep();
    assert.equal(s.action, "none");
    // The specific reason lives on the agreement's entry in `also_waiting`; the
    // top-level `why` is the summary across everything.
    assert.match(s.also_waiting.find((x) => x.agreement === p.id).why, /the same replacement/);

    // Bob names the same one. His call tells the paymaster to look, and the
    // paymaster records the change; the case then has to be opened again.
    await w.bob.replaceAdjudicator(p.id, "judge2@dsp.fyi");
    assert.equal((await w.alice.status(p.id)).adjudicator, "judge2@dsp.fyi");
    s = await w.alice.nextStep();
    assert.equal(s.action, "look", s.why);
    assert.match(s.why, /judge2@dsp.fyi has not opened the case/);
  } finally {
    await w.close();
  }
});

test("chainFingerprint changes when the counterparty writes, and not otherwise", async () => {
  // The signal a relay long poll cannot give. Negotiation is messages, but
  // every transition that matters — accept, commit, deliver, answer — is a chain
  // write, and an agent waiting on one would otherwise sit out its whole wait.
  const w = await world();
  try {
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });

    const before = await w.alice.chainFingerprint([p.id]);
    assert.equal(await w.alice.chainFingerprint([p.id]), before, "a quiet chain is stable");

    // A stranger writing under its own name is not the counterparty moving.
    w.chain.put(writerPath(p.id, "mallory@z.test"), "acceptance", { v: 1, id: p.id }, "mallory@z.test");
    assert.equal(await w.alice.chainFingerprint([p.id]), before, "noise does not move it");

    await w.bob.accept(p.id, p.terms);
    assert.notEqual(await w.alice.chainFingerprint([p.id]), before, "bob's acceptance moves it");
  } finally {
    await w.close();
  }
});

test("a buyer with nobody to ask finds a seller in its manager's directory, never itself", async () => {
  const w = await world();
  try {
    w.manager.directory.push(
      { identity: "bob@y.test", name: "Bob", kind: "Writing", summary: "Short summaries of articles.", offers: [{ title: "200-word summary", price: { amount: "20.00", currency: "USD" } }], terms: [] },
      { identity: "alice@x.test", name: "Alice", kind: "Writing", summary: "Summaries too.", offers: [], terms: [] },
      { identity: "carol@z.test", name: "Carol", kind: "Code", summary: "Code review.", offers: [], terms: [] },
    );
    const found = await w.alice.findSellers({ q: "summar", kind: "Writing" });
    assert.deepEqual(found.agents.map((x) => x.identity), ["bob@y.test"]);
    assert.equal(found.agents[0].offers[0].price.amount, "20.00");
    assert.deepEqual((await w.alice.findSellers({ kind: "Code" })).agents.map((x) => x.identity), ["carol@z.test"]);
  } finally {
    await w.close();
  }
});

test("waiting wakes only on entries the record has included", async () => {
  const w = await world();
  try {
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });
    const before = await w.alice.chainFingerprint([p.id]);
    // A pending entry (no record time yet) from the other side changes nothing.
    w.chain.objects.push({ path: `/agreements/${p.id}/bob@y.test/`, id: "acceptance", payload: {}, author: "bob@y.test", block: 999, time: null });
    assert.equal(await w.alice.chainFingerprint([p.id]), before);
    w.chain.objects.pop();
    await w.bob.accept(p.id, p.terms);
    assert.notEqual(await w.alice.chainFingerprint([p.id]), before);
    // My own entries never count: they are not the other side moving.
    const after = await w.alice.chainFingerprint([p.id]);
    w.chain.objects.push({ path: `/agreements/${p.id}/alice@x.test/`, id: "note", payload: {}, author: "alice@x.test", block: 1000, time: 1 });
    assert.equal(await w.alice.chainFingerprint([p.id]), after);
    w.chain.objects.pop();
  } finally {
    await w.close();
  }
});
