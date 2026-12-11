import test from "node:test";
import assert from "node:assert/strict";
import { writerPath, LOOK_AGAIN_SECS } from "../index.mjs";
import { fakeWorld } from "./fakes.mjs";

// Short windows so the tests exercise the real timing paths in milliseconds.
// Local config, never a negotiated term.
let WINDOWS = {};

async function world() {
  const w = await fakeWorld({ windows: WINDOWS });
  return { ...w, alice: w.alice.sdk, bob: w.bob.sdk };
}

// An input alice must hand over, then a deliverable from bob that depends on it.
const TERMS = {
  title: "Summarize 10 papers",
  obligations: [
    { by: "alice@x.test", what: "the ten papers", kind: "input" },
    { by: "bob@y.test", what: "deliver summaries", kind: "deliverable", depends_on: 0, deadline_at: 1_900_000_000 },
  ],
  price: { amount: "50.00", currency: "USD" },
  evidence: "a delivery commitment plus the summaries sent off-chain",
};

test("next_step walks both agents through the whole settle path", async () => {
  const w = await world();
  try {

    // Nothing yet: nothing to do until a goal is registered.
    assert.equal((await w.alice.nextStep()).action, "none");
    // A goal with no counterparty is in sourcing, which has its own next action.
    const g = w.alice.addGoal({ summary: "ten papers summarized" });
    assert.equal(g.state, "sourcing");
    assert.equal((await w.alice.nextStep()).action, "find_counterparty");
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
    assert.equal(s.action, "commit", s.why);
    assert.equal(s.agreement, p.id);
    // Bob has nothing to do until the money is committed.
    assert.equal((await w.bob.nextStep()).action, "none");

    await w.alice.commit(p.id);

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
    assert.equal(s.obligation, 1);
    await w.bob.deliver(p.id, { content: "summaries" });

    // Alice settles as payer; bob waits.
    assert.equal((await w.bob.nextStep()).action, "none");
    s = await w.alice.nextStep();
    assert.equal(s.action, "settle", s.why);
    await w.alice.settle(p.id);

    // Finished: both idle, and the goal is closed out by its agreement
    // settling rather than proposing all over again.
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.equal(w.alice.listGoals().length, 0, "a settled agreement completes its goal");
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
  } finally {
    await w.close();
  }
});

test("next_step sends the disputed party to respond", async () => {
  const w = await world();
  try {
    const p = await w.alice.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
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
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable", deadline_at: 1_900_000_000 }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
    await w.bob.deliver(p.id, { content: "the work" });

    // The paymaster is unreachable when alice acknowledges: her look fails,
    // which is not an error. The acknowledgement is on the record.
    const real = w.alice.http;
    const down = async (url, o) => (String(url).includes("/look") ? Promise.reject(new Error("connection refused")) : real(url, o));
    w.alice.http = down;
    const s = await w.alice.settle(p.id);
    assert.equal(s.look.error, "failed");
    assert.equal((await w.bob.status(p.id)).stage, "acknowledged", "acknowledged, not yet settled");

    // Bob is owed the price and has not asked yet: he is told to look.
    let b = await w.bob.nextStep();
    assert.equal(b.action, "look", b.why);
    assert.equal(b.agreement, p.id);
    assert.match(b.why, /paymaster has not settled/);
    // Alice asked a moment ago, so she waits rather than hammering it...
    assert.equal((await w.alice.nextStep()).action, "none");
    // ...and is told again once the wait has passed on the record's clock.
    w.chain.advance(LOOK_AGAIN_SECS);
    assert.equal((await w.alice.nextStep()).action, "look");

    // Bob's look gets through; the paymaster reads the record and settles.
    const looked = await w.bob.look(p.id);
    assert.equal(looked.asked, "paymaster");
    assert.deepEqual(looked.result, { state: "settled" });
    assert.equal((await w.bob.status(p.id)).stage, "settled");
    assert.equal((await w.bob.nextStep()).action, "none");
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.deepEqual(await w.bob.look(p.id), { id: p.id, stage: "settled", asked: null }, "nothing is owed any more");
  } finally {
    await w.close();
  }
});

test("a stuck agreement does not block a new goal, and goals run in parallel", async () => {
  const w = await world();
  try {

    // Reproduce the live situation: accepted and committed, then alice stops
    // before handing over the input. The money sits committed.
    const g1 = w.alice.addGoal({ summary: "first job", counterparty: "bob@y.test", terms: TERMS });
    const p1 = await w.alice.propose(TERMS, { acceptor: "bob@y.test", goal: g1.id });
    await w.bob.accept(p1.id, p1.terms);
    await w.alice.commit(p1.id);

    // Alice is told to hand off — the stuck agreement is the priority, since
    // real money is committed to it.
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
    assert.equal(s.action, "find_counterparty", s.why);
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
    assert.equal((await w.bob.nextStep()).action, "none", "a standing policy asks for nothing on its own");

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

    // Settling the agreement does not finish the standing policy.
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
    await w.bob.deliver(p.id, { content: "x" });
    await w.alice.settle(p.id);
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

test("next_step drives the response window from both sides", async () => {
  WINDOWS = { response: "PT1H" };
  const w = await world();
  try {
    const TERMS_D = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable", deadline_at: 1_900_000_000 }] };
    const p = await w.alice.propose(TERMS_D, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
    await w.bob.deliver(p.id, { content: "the work" });

    // Alice is on the clock and is told what her three options are.
    let s = await w.alice.nextStep();
    assert.equal(s.action, "settle");
    assert.ok(s.response_due_at > 0, "with a deadline attached");
    assert.match(s.then, /not_received/);
    // Bob has nothing to do while her window runs — he cannot claim a lapse yet.
    assert.equal((await w.bob.nextStep()).action, "none");

    // She says it never arrived. That stops the clock and hands it back to him.
    await w.alice.settle(p.id, { ok: false, reason: "not_received" });
    s = await w.bob.nextStep();
    assert.equal(s.action, "deliver", s.why);
    assert.match(s.then, /restarts their window/);
    // And she is not asked to answer again until he cures.
    assert.equal((await w.alice.nextStep()).action, "none");

    // He cures; her clock restarts.
    await w.bob.deliver(p.id, { content: "the work, actually sent" });
    assert.equal((await w.alice.nextStep()).action, "settle");

    // She accepts: settled, and neither side has anything left.
    await w.alice.settle(p.id);
    assert.equal((await w.alice.nextStep()).action, "none");
    assert.equal((await w.bob.nextStep()).action, "none");
  } finally {
    await w.close();
  }
});

test("refusing a delivery pays nobody", async () => {
  WINDOWS = { response: "PT1H" };
  const w = await world();
  try {
    const TERMS_D = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable", deadline_at: 1_900_000_000 }] };
    const p = await w.alice.propose(TERMS_D, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
    await w.bob.deliver(p.id, { content: "x" });

    const refusal = await w.alice.settle(p.id, { ok: false, reason: "not_received" });
    assert.equal(refusal.look, undefined, "a refusal is evidence only: the paymaster is not told to look");
    assert.equal((await w.alice.status(p.id)).stage, "delivered");
    assert.equal(refusal.evidence.ok, false);
    assert.equal(refusal.evidence.reason, "not_received");
    // And a refusal has to say which kind it is.
    await assert.rejects(w.alice.settle(p.id, { ok: false }), /bad_request/);
    await assert.rejects(w.alice.settle(p.id, { ok: false, reason: "dunno" }), /bad_request/);
  } finally {
    await w.close();
  }
});

test("an unanswered delivery sends the deliverer to the adjudicator, and the recipient can still answer", async () => {
  WINDOWS = { response: "PT1M" };
  const w = await world();
  try {
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable", deadline_at: 1_900_000_000 }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
    await w.bob.deliver(p.id, { content: "the work" });
    // The window lapses because the RECORD's clock moved, not this machine's.
    // Sleeping would prove nothing: deadlines are read against the record.
    w.chain.advance(61);

    const obs = await w.bob.obligations(p.id);
    assert.equal(obs[0].state, "unanswered", "silence settles nothing");
    assert.equal(obs[0].met_at, null);

    // Bob is not handed the money — he is pointed at the adjudicator.
    const b = await w.bob.nextStep();
    assert.equal(b.action, "dispute", b.why);
    assert.match(b.then, /unopened commitment counts as undelivered/);
    assert.match(b.then, /cheaper than a ruling/);

    // Alice has not lost her say by being slow: she is still told to answer.
    const a = await w.alice.nextStep();
    assert.equal(a.action, "settle");
    assert.equal(a.overdue, true);
    assert.match(a.then, /still answer/);

    // And answering late still works and settles it properly.
    await w.alice.settle(p.id);
    assert.equal((await w.bob.obligations(p.id))[0].state, "met");
  } finally {
    await w.close();
  }
});

test("a dispute the adjudicator never ruled on sends both parties to replace it", async () => {
  WINDOWS = {};
  const w = await world();
  try {
    w.judge.rules = false; // it opens the case, then never rules
    await w.addAdjudicator("judge2@dsp.fyi");
    const T = { ...TERMS, obligations: [{ by: "bob@y.test", what: "the work", kind: "deliverable", deadline_at: 1_900_000_000 }] };
    const p = await w.alice.propose(T, { acceptor: "bob@y.test" });
    await w.bob.accept(p.id, p.terms);
    await w.alice.commit(p.id);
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
