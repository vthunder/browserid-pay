// agreement-v2.md "The deal's clock", as `dealClock` reads it (pure), and
// the escrow (v1) agreements already on a record, which stay readable.
import test from "node:test";
import assert from "node:assert/strict";
import { dealClock, scheduleFor, longestRun, whenText, agreementId, writerPath, evidencePath } from "../index.mjs";
import { fakeWorld, PAYMASTER, JUDGE } from "./fakes.mjs";

const S = { deliver_secs: 100, review_secs: 50, max_revisions: 1 };
const roles = { payer: "a", payee: "b" };
const ev = (id, kind, by, time, extra = {}) => ({ id, kind, by, time, block: time, ...extra });
const clock = (evidence, now, o = {}) => dealClock({ schedule: S, roles, approved_at: 1000, evidence, now, ...o });

test("scheduleFor: defaults per payment kind, members given win, out of range refused", () => {
  assert.deepEqual(scheduleFor(), { deliver_secs: 21600, review_secs: 21600, max_revisions: 2 });
  assert.deepEqual(scheduleFor("held"), { deliver_secs: 21600, review_secs: 21600, max_revisions: 1 });
  assert.deepEqual(scheduleFor("on_completion", { review_secs: 60, max_revisions: 0 }), { deliver_secs: 21600, review_secs: 60, max_revisions: 0 });
  for (const bad of [{ deliver_secs: -1 }, { review_secs: "60" }, { max_revisions: 10.5 }]) assert.throws(() => scheduleFor("on_completion", bad), { code: "bad_schedule" });
  assert.throws(() => scheduleFor("escrow"), { code: "bad_schedule" });
  assert.equal(longestRun(S), (100 + 50) * 2);
  assert.match(whenText(S, "payer"), /^The buyer pays when the work is done\. The seller has 1m 40s for each delivery.*50s to accept, ask for changes \(up to 1 round of changes\) or dispute, and silence means accepted/);
});

test("before approval the clock has not started; the payer's side is to have it approved", () => {
  const c = dealClock({ schedule: S, roles, approved_at: null, evidence: [ev("d", "delivery", "b", 5)], now: 10 });
  assert.deepEqual([c.state, c.turn, c.rounds], ["awaiting_approval", "payer", []]);
});

test("delivering, then review, then accepted by acknowledgement", () => {
  let c = clock([], 1050);
  assert.deepEqual([c.state, c.turn, c.next_deadline, c.next_deadline_is], ["delivering", "payee", 1100, "delivery"]);
  const d = ev("d1", "delivery", "b", 1090);
  c = clock([d], 1100);
  assert.deepEqual([c.state, c.turn, c.next_deadline, c.next_deadline_is], ["review", "payer", 1140, "review"]);
  c = clock([d, ev("k", "acknowledgement", "a", 1120, { ok: true })], 1200);
  assert.deepEqual([c.state, c.accepted, c.accepted_at, c.turn, c.rounds[0].ended], ["accepted", "acknowledged", 1120, "paymaster", "accepted"]);
});

test("one block: the block's order decides, not the order the parties are read in", () => {
  // The buyer's evidence is read first; the record has the delivery first.
  const k = ev("k", "acknowledgement", "a", 1095, { ok: true, block: 7, position: 1 });
  const d = ev("d1", "delivery", "b", 1095, { block: 7, position: 0 });
  assert.equal(clock([k, d], 1100).state, "accepted");
});

test("silence: the window ends with nothing, and the delivery is accepted at its end", () => {
  const d = ev("d1", "delivery", "b", 1090);
  assert.equal(clock([d], 1140).state, "review", "the window's last second still counts");
  const c = clock([d], 1141);
  assert.deepEqual([c.state, c.accepted, c.accepted_at], ["accepted", "silence", 1140]);
  // An answer after the window changes nothing.
  assert.equal(clock([d, ev("x", "changes", "a", 1150)], 1160).accepted, "silence");
});

test("a counted request for changes starts the next round from its own time; one beyond max_revisions is ignored", () => {
  const evs = [ev("d1", "delivery", "b", 1090), ev("c1", "changes", "a", 1100)];
  let c = clock(evs, 1150);
  assert.deepEqual([c.state, c.round, c.revisions_used, c.revisions_left, c.next_deadline], ["delivering", 1, 1, 0, 1200]);
  assert.deepEqual(c.rounds[0], { round: 0, starts_at: 1000, deliver_by: 1100, delivery: "d1", delivered_at: 1090, review_by: 1140, ended: "changes", ended_at: 1100, changes: "c1" });
  evs.push(ev("d2", "delivery", "b", 1180), ev("c2", "changes", "a", 1190));
  c = clock(evs, 1200);
  assert.deepEqual([c.state, c.round, c.revisions_used], ["review", 1, 1], "the second request is past max_revisions: the window keeps running");
  c = clock(evs, 1231);
  assert.deepEqual([c.state, c.accepted], ["accepted", "silence"]);
});

test("a missed delivery ends the deal; a late delivery, or one before approval, or the payer's, does not count", () => {
  assert.deepEqual([clock([], 1101).state, clock([], 1101).turn, clock([], 1101).missed_delivery], ["missed", null, true]);
  assert.equal(clock([ev("late", "delivery", "b", 1101)], 1102).state, "missed");
  assert.equal(clock([ev("early", "delivery", "b", 999), ev("mine", "delivery", "a", 1010)], 1050).state, "delivering");
  // A missed round after changes ends it as well.
  assert.equal(clock([ev("d1", "delivery", "b", 1090), ev("c1", "changes", "a", 1100)], 1201).state, "missed");
});

test("a dispute by either party after approval and before acceptance stops the clock; others do not", () => {
  const d = ev("d1", "delivery", "b", 1090);
  let c = clock([d, ev("x", "dispute", "b", 1110)], 5000);
  assert.deepEqual([c.state, c.disputed_by, c.disputed_at, c.dispute, c.turn], ["disputed", "b", 1110, "x", "adjudicator"]);
  assert.equal(clock([ev("x", "dispute", "a", 1050)], 5000).state, "disputed", "while delivering too");
  assert.equal(clock([ev("x", "dispute", "a", 999)], 1050).state, "delivering", "a dispute before approval does not count");
  assert.equal(clock([ev("x", "dispute", "z", 1050)], 1060).state, "delivering", "a stranger's does not count");
  c = clock([d, ev("k", "acknowledgement", "a", 1100, { ok: true }), ev("x", "dispute", "a", 1110)], 5000);
  assert.equal(c.state, "accepted", "after acceptance a dispute changes nothing");
});

test("an acknowledgement with ok: false is ignored, and an unconfirmed entry has not landed", () => {
  const d = ev("d1", "delivery", "b", 1090);
  assert.equal(clock([d, ev("n", "acknowledgement", "a", 1100, { ok: false })], 1120).state, "review");
  assert.equal(clock([{ ...d, time: null }], 1050).state, "delivering");
  // Without the record's now, no deadline is taken to have passed.
  assert.equal(clock([d], null).state, "review");
});

test("an escrow (v1) agreement already on the record is still read, and can still be settled", async () => {
  const w = await fakeWorld();
  try {
    const now = await w.chain.now();
    const terms = { v: 1, salt: "s", money_salt: "m", title: "old", obligations: [{ by: "bob@y.test", what: "x", deadline_at: now + 9999 }], price: { amount: "10.00", currency: "USD" } };
    const proposal = { v: 1, mode: "public", terms, parties: { proposer: "alice@x.test", acceptor: "bob@y.test" }, roles: { payer: "alice@x.test", payee: "bob@y.test" },
      adjudicator: JUDGE, paymaster: PAYMASTER, fees: { paymaster: "0.50", adjudicator: "5.00" }, expires_at: now + 3600 };
    const id = agreementId(proposal);
    w.chain.put(writerPath(id, "alice@x.test"), "proposal", proposal, "alice@x.test");
    w.chain.put(writerPath(id, "bob@y.test"), "acceptance", { v: 1, id }, "bob@y.test");
    w.chain.put(writerPath(id, PAYMASTER), "committed", { v: 1, id }, PAYMASTER);
    w.chain.put(`${evidencePath(id, "bob@y.test")}`, "ev_d", { v: 1, id, kind: "delivery", by: "bob@y.test", commitment: "sha256:00" }, "bob@y.test");
    let st = await w.alice.sdk.status(id);
    assert.deepEqual([st.v, st.stage, st.done, st.committed], [1, "delivered", false, { v: 1, id }]);
    assert.equal(st.clock, undefined, "no v2 clock on an escrow deal");
    const s = await w.alice.sdk.nextStep();
    assert.deepEqual([s.agreement, s.action], [id, "accept_delivery"]);
    await assert.rejects(w.alice.sdk.approve(id), (e) => e.code === "unknown_agreement" || e.code === "escrow_retired");
    await assert.rejects(w.alice.sdk.requestChanges(id, "x"), (e) => e.code === "escrow_retired");
    await w.alice.sdk.acceptDelivery(id);
    st = await w.bob.sdk.status(id);
    assert.equal(st.stage, "acknowledged");
    w.chain.put(writerPath(id, PAYMASTER), "settled", { v: 1, id, outcome: "acknowledged" }, PAYMASTER);
    st = await w.bob.sdk.status(id);
    assert.deepEqual([st.stage, st.done, st.outcome], ["settled", true, "acknowledged"]);
    // And a v1 proposal never accepted is retired, not acted on.
    const p2 = { ...proposal, expires_at: now + 3601 };
    const id2 = agreementId(p2);
    w.chain.put(writerPath(id2, "alice@x.test"), "proposal", p2, "alice@x.test");
    w.bob.sdk.terms.set(id2, { terms, proposal: p2 });
    const b = await w.bob.sdk.nextStep();
    assert.equal(b.action, "none");
    assert.match(b.also_waiting.find((x) => x.agreement === id2).why, /escrow is retired/);
  } finally { await w.close(); }
});

test("a held deal ruled for the buyer ends with nothing charged and the hold released", async () => {
  const w = await fakeWorld({ holds: 7 * 86400 });
  try {
    w.judge.ruling = { outcome: "payer", fee: "payee", reasoning: "Nothing usable arrived.", late_party: "payee", partial: false };
    const p = await w.alice.sdk.propose({ title: "t", obligations: [{ by: "bob@y.test", what: "x" }], price: { amount: "50.00", currency: "USD" } }, { acceptor: "bob@y.test", payment: "held" });
    await w.bob.sdk.accept(p.id, p.terms);
    await w.alice.sdk.approve(p.id);
    await w.bob.sdk.deliver(p.id, { content: "junk" });
    await w.alice.sdk.dispute(p.id, { note: "junk" });
    await w.bob.sdk.respond(p.id, { reveal: true });
    const st = await w.alice.sdk.status(p.id);
    assert.deepEqual([st.stage, st.done, st.outcome, st.payment_state], ["ended", true, "ruled_for_payer", "released"]);
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000);
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "paid"), null, "no paymaster entry beyond approved");
  } finally { await w.close(); }
});

test("record order, not time, says what comes after the approval and after a request for changes", () => {
  const roles = { payer: "p@x.test", payee: "q@y.test" };
  const S = { deliver_secs: 100, review_secs: 50, max_revisions: 1 };
  const c = (evidence) => dealClock({ schedule: S, roles, approved_at: 1000, approved_block: 5, evidence, now: 1001 });
  // Same second as the approval, later block: counts.
  assert.equal(c([{ kind: "delivery", by: roles.payee, time: 1000, block: 6 }]).state, "review");
  // The approval's own block: does not.
  assert.equal(c([{ kind: "delivery", by: roles.payee, time: 1000, block: 5 }]).state, "delivering");
  // A redelivery in the same second as the request for changes counts.
  assert.equal(c([
    { kind: "delivery", by: roles.payee, time: 1000, block: 6 },
    { kind: "changes", by: roles.payer, time: 1001, block: 7 },
    { kind: "delivery", by: roles.payee, time: 1001, block: 8 },
  ]).state, "review");
});
