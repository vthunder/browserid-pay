import test from "node:test";
import assert from "node:assert/strict";
import { totalOf, agreementId, isAgreementId, writerPath, evidencePath, termsParts, commitment } from "../index.mjs";
import { fakeWorld, REPO, PAYMASTER, JUDGE } from "./fakes.mjs";

const world = fakeWorld;

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
  evidence: "a delivery commitment plus the summaries sent off-chain",
};

test("propose → accept → approve → deliver → accept the delivery: paid at completion", async () => {
  const w = await world();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    assert.ok(isAgreementId(p.id), p.id);
    assert.equal(p.id, agreementId(p.proposal), "the id is the proposal's hash");
    assert.equal(p.proposal.id, undefined, "the proposal carries no id");
    assert.equal(p.terms.id, undefined, "nor do the terms");
    assert.deepEqual(Object.keys(termsParts(p.terms).money).sort(), ["contribution", "fees", "payment", "price", "salt", "schedule", "v"]);
    assert.equal(p.terms.v, 2);
    assert.equal(p.proposal.v, 2);
    // Paid when the work is done, on the default schedule, shown in the clear too.
    assert.equal(p.terms.payment, "on_completion");
    assert.deepEqual(p.terms.schedule, { deliver_secs: 21600, review_secs: 21600, max_revisions: 2 });
    assert.deepEqual([p.proposal.payment, p.proposal.schedule], [p.terms.payment, p.terms.schedule]);
    assert.equal(p.terms.latest_deadline_at, undefined, "the schedule is the deal's timing");
    assert.equal(p.terms.fees.paymaster, "0.50", "the paymaster's listed fee");
    assert.equal(p.terms.fees.adjudicator, "5.00");
    assert.equal(p.terms.contribution.percentage, 1);
    assert.equal(totalOf(p.terms), 5000 + 50 + 500 + 50);
    assert.equal(p.proposal.commitment, p.commitment);
    assert.equal(p.proposal.terms, undefined, "commitment mode hides terms");
    assert.deepEqual(p.proposal.roles, { payer: "alice@x.test", payee: "bob@y.test" });
    assert.equal(p.proposal.paymaster, PAYMASTER, "the paymaster is named by identity, not by URL");
    assert.equal(p.proposal.adjudicator, JUDGE);
    assert.equal(p.proposal.min_reputation, undefined);
    // ONE consent card for alice's person, and the only grant on it is the
    // record-write grant: an agent needs nothing at the paymaster. These
    // scopes are what the PERSON sees, so pin them: widening this silently is
    // exactly what the card exists to prevent.
    assert.equal(w.alice.agent.cards.length, 1, "one card");
    assert.deepEqual(w.alice.agent.cards[0], [{ audience: REPO, scopes: [
      "action:post",
      "path:/agreements/**",
      "path:/u/alice@x.test/**",
      "path:/communities/**",
    ] }]);
    // On the record: the proposal at the proposer's own place under the id,
    // written under her person's grant.
    assert.equal(writerPath(p.id, "alice@x.test"), `/agreements/${p.id}/alice@x.test/`);
    const onChain = await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal");
    assert.equal(onChain.author, "alice@x.test");
    assert.equal(onChain.grantor, "al@people.test", "the record says whose grant the entry was written under");
    assert.equal(onChain.payload.parties.proposer, "alice@x.test");
    assert.equal(onChain.headers["Content-Schema"], "agreement.proposal.v1");
    assert.match(onChain.headers["Public-Key"], /^mldsa44:[0-9a-f]{2624}$/);
    assert.ok(onChain.headers["Auth-Cert"].split("~").length === 4);

    // Bob accepts with the terms alice sent off-chain.
    const a = await w.bob.sdk.accept(p.id, p.terms);
    assert.deepEqual(a.acceptance, { v: 1, id: p.id }, "the acceptance names the id and nothing else");
    assert.equal((await w.chain.get(writerPath(p.id, "bob@y.test"), "acceptance")).author, "bob@y.test");
    assert.equal((await w.bob.sdk.status(p.id)).stage, "binding");
    assert.equal(w.bob.agent.cards.length, 1, "bob's person was asked for the record-write grant and nothing else");

    // Alice (payer) asks her manager; the manager asks the paymaster under her
    // person's grant; the paymaster writes `approved`. Nothing is charged.
    const c = await w.alice.sdk.approve(p.id);
    assert.deepEqual(c, { state: "approved", held: false });
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000, "approval charges nothing");
    const asked = w.manager.calls.find((x) => x.path === "/api/approve");
    assert.deepEqual(Object.keys(asked.body).sort(), ["agreement", "presentation", "terms"]);
    assert.equal(asked.body.agreement, p.id);
    assert.deepEqual(asked.body.terms, { money: termsParts(p.terms).money, rest_hash: commitment(termsParts(p.terms).rest) }, "the manager is shown the money part and the hash of the rest");
    const signIn = JSON.parse(Buffer.from(asked.body.presentation.split("~")[2].split(".")[1], "base64url").toString());
    assert.deepEqual([signIn.grantor, signIn.grantee, signIn.audience], ["alice@x.test", "alice@x.test", w.manager.origin], "the agent is signed in to the manager as itself");
    const paid = w.paymaster.calls.find((x) => x.path === "/api/approve");
    const grant = JSON.parse(Buffer.from(paid.body.presentation.split("~")[2].split(".")[1], "base64url").toString());
    assert.deepEqual([grant.grantor, grant.grantee, grant.audience], ["al@people.test", w.manager.identity, w.paymaster.origin], "the paymaster is shown the person's grant to the manager");
    assert.equal((await w.chain.get(writerPath(p.id, PAYMASTER), "approved")).author, PAYMASTER);
    const active = await w.alice.sdk.status(p.id);
    assert.equal(active.stage, "approved");
    assert.deepEqual(active.approved, { v: 2, id: p.id, held: false });
    assert.deepEqual([active.turn, active.waiting_on, active.payment_state], ["payee", "bob@y.test", "approved"]);
    assert.equal(active.next_deadline, active.clock.approved_at + 21600, "the seller has deliver_secs from approval");
    assert.deepEqual((await w.alice.sdk.approve(p.id)), { state: "approved", held: false }, "a repeat returns the first result");
    await assert.rejects(w.bob.sdk.approve(p.id), /not_payer/);
    await assert.rejects(w.alice.sdk.acceptDelivery(p.id), (e) => e.code === "not_in_review", "nothing to accept before a delivery");

    // Bob delivers, alice accepts: the acknowledgement goes on the record and
    // the paymaster is told to look, which charges her.
    const d = await w.bob.sdk.deliver(p.id, { content: { summaries: ["…"] }, note: "done" });
    assert.match(d.evidence.commitment, /^sha256:/);
    assert.equal((await w.chain.get(evidencePath(p.id, "bob@y.test"), d.evidence_id)).author, "bob@y.test", "evidence sits at its writer's place");
    assert.equal(d.evidence.content, undefined);
    const delivered = await w.alice.sdk.status(p.id);
    assert.equal(delivered.stage, "delivered");
    assert.deepEqual([delivered.turn, delivered.waiting_on, delivered.next_deadline_is], ["payer", "alice@x.test", "review"]);
    const s = await w.alice.sdk.acceptDelivery(p.id, { note: "thanks" });
    assert.deepEqual(s.look, { state: "paid" });
    assert.equal(s.evidence.ok, true);
    const looked = w.paymaster.calls.find((x) => x.path === `/api/agreements/${p.id}/look`);
    assert.equal(looked.method, "POST");
    assert.equal(looked.body, null, "the look carries no body and no sign-in");
    const st = await w.bob.sdk.status(p.id);
    assert.deepEqual([st.stage, st.done, st.outcome, st.payment_state, st.turn], ["paid", true, "acknowledged", "paid", null]);
    assert.deepEqual(st.paid, { v: 2, id: p.id, accepted: "acknowledged", late: false });
    assert.deepEqual(st.evidence.map((e) => e.kind), ["delivery", "acknowledgement"]);
    // The price, the paymaster's fee and the 1% contribution; no adjudicator's fee without a ruling.
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000 - 5000 - 50 - 50);
    assert.equal(w.paymaster.accounts.get("bo@people.test").balance, 100000 + 5000);
    assert.equal(w.alice.agent.cards.filter((card) => !card[0].self).length, 1, "the whole agreement asked alice's person for one card");
  } finally { await w.close(); }
});

test("only listed services that check out are offered and used; one left behind by a retired identity is reported apart", async () => {
  const w = await world();
  try {
    // Listed first, but its site now answers as someone else (judge2 after
    // judge.dsp.fyi became judge3, 2026-12-13).
    w.chain.put("/providers/adjudicators/aaa-retired@z.test/", "listing", { ...w.judge.listing, identity: "aaa-retired@z.test" }, "aaa-retired@z.test");
    w.chain.put("/providers/paymasters/aaa-retired@z.test/", "listing", { ...w.paymaster.listing, identity: "aaa-retired@z.test" }, "aaa-retired@z.test");
    // The record lists in its own order; put the stale ones first.
    const list = w.chain.list.bind(w.chain);
    w.chain.list = async (prefix) => (await list(prefix)).sort((a, b) => b.path.includes("aaa-retired") - a.path.includes("aaa-retired"));
    // discover offers only the ones that check out, and names the others apart.
    const d = await w.alice.sdk.discover();
    assert.equal(d.adjudicators.some((x) => x.identity === "aaa-retired@z.test"), false);
    assert.equal(d.paymasters.some((x) => x.identity === "aaa-retired@z.test"), false);
    assert.deepEqual(d.not_usable.map((x) => [x.kind, x.identity, x.problem]).sort(), [
      ["adjudicator", "aaa-retired@z.test", "adjudicator_unverified"],
      ["paymaster", "aaa-retired@z.test", "paymaster_unverified"],
    ]);
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    assert.equal(JSON.stringify(p).includes("aaa-retired"), false, "neither stale listing was used");
    assert.match(JSON.stringify(p), new RegExp(JUDGE.replace(/[.+]/g, "\\$&")));
    // Named, it is still refused.
    await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", adjudicator: "aaa-retired@z.test" }), (e) => e.code === "adjudicator_unverified");
  } finally { await w.close(); }
});

test("payment runs either direction, and the payer's manager is the one that has it approved", async () => {
  const w = await world();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", payer: "bob@y.test" });
    assert.deepEqual(p.proposal.roles, { payer: "bob@y.test", payee: "alice@x.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    await assert.rejects(w.alice.sdk.approve(p.id), /not_payer/);
    assert.deepEqual(await w.bob.sdk.approve(p.id), { state: "approved", held: false });
  } finally { await w.close(); }
});

test("a service is used only when its listing and its well-known document agree", async () => {
  const w = await world();
  try {
    // An identity whose listing points at somebody else's site.
    w.chain.put("/providers/paymasters/thief@z.test/", "listing", { ...w.paymaster.listing, identity: "thief@z.test" }, "thief@z.test");
    await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", paymaster: "thief@z.test" }), (e) => e.code === "paymaster_unverified");
    w.chain.put("/providers/adjudicators/thief@z.test/", "listing", { ...w.judge.listing, identity: "thief@z.test" }, "thief@z.test");
    await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", adjudicator: "thief@z.test" }), (e) => e.code === "adjudicator_unverified");
    // An identity with no listing at all.
    await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", paymaster: "nobody@z.test" }), (e) => e.code === "no_paymaster");
    // Nothing was posted for any of them.
    assert.deepEqual(await w.alice.sdk.mine(), []);
    await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", paymaster: PAYMASTER, adjudicator: JUDGE });
  } finally { await w.close(); }
});

test("accept refuses a bad commitment and a wrong party, and embeds no credential", async () => {
  const w = await world();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await assert.rejects(w.bob.sdk.accept(p.id, { ...p.terms, price: { amount: "1.00", currency: "USD" } }), /commitment_mismatch/);
    const carol = w.mk("carol@z.test", "ca@people.test");
    await assert.rejects(carol.sdk.accept(p.id, p.terms), /not_acceptor/);
    // Nothing that expires is published: neither entry carries a presentation,
    // so an acceptance long after the proposal still stands. Whether the payer
    // can pay is settled where the money moves, at the approval.
    const onChain = await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal");
    assert.equal(onChain.payload.bundle, undefined, "no presentation embedded in the proposal");
    w.chain.advance(3600);
    const acc = await w.bob.sdk.accept(p.id, p.terms);
    assert.equal(acc.acceptance.bundle, undefined, "nor in the acceptance");
    // Past its expiry a proposal can no longer be accepted.
    const p2 = await w.alice.sdk.propose({ ...TERMS, title: "second" }, { acceptor: "bob@y.test" });
    w.chain.advance(7 * 3600);
    await assert.rejects(w.bob.sdk.accept(p2.id, p2.terms), /expired/);
  } finally { await w.close(); }
});

test("propose takes payment and schedule; accept checks the clear copies agree with the terms; escrow is retired", async () => {
  const w = await world();
  try {
    // Defaults per payment kind, and the members given win.
    const held = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", payment: "held" });
    assert.deepEqual([held.terms.payment, held.terms.schedule], ["held", { deliver_secs: 21600, review_secs: 21600, max_revisions: 1 }]);
    const quick = await w.alice.sdk.propose({ ...TERMS, title: "quick" }, { acceptor: "bob@y.test", schedule: { deliver_secs: 3600, max_revisions: 0 } });
    assert.deepEqual(quick.proposal.schedule, { deliver_secs: 3600, review_secs: 21600, max_revisions: 0 });
    // Out of range: refused before anything is written.
    const before = w.chain.objects.length;
    for (const bad of [{ deliver_secs: 0 }, { review_secs: 1.5 }, { max_revisions: 11 }, { max_revisions: -1 }]) {
      await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", schedule: bad }), (e) => e.code === "bad_schedule", JSON.stringify(bad));
    }
    await assert.rejects(w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", payment: "escrow" }), (e) => e.code === "bad_schedule");
    assert.equal(w.chain.objects.length, before);
    // An obligation's deadline is dropped, not signed and ignored.
    const dated = await w.alice.sdk.propose({ ...TERMS, title: "dated", obligations: [{ by: "bob@y.test", what: "x", deadline_at: 5 }] }, { acceptor: "bob@y.test" });
    assert.deepEqual(dated.terms.obligations, [{ by: "bob@y.test", what: "x" }]);

    // A proposal whose clear schedule differs from the terms it committed to.
    const lying = { ...quick.proposal, schedule: { deliver_secs: 3600, review_secs: 60, max_revisions: 0 }, expires_at: quick.proposal.expires_at + 1 };
    const lid = agreementId(lying);
    await w.alice.sdk.post(writerPath(lid, "alice@x.test"), "proposal", lying, "agreement.proposal.v1");
    await assert.rejects(w.bob.sdk.accept(lid, quick.terms), (e) => e.code === "terms_inconsistent" && /schedule/.test(e.message));
    // An escrow (v1) proposal can no longer be accepted.
    const v1 = { ...quick.proposal, v: 1, payment: undefined, schedule: undefined, expires_at: quick.proposal.expires_at + 2 };
    const vid = agreementId(JSON.parse(JSON.stringify(v1)));
    await w.alice.sdk.post(writerPath(vid, "alice@x.test"), "proposal", JSON.parse(JSON.stringify(v1)), "agreement.proposal.v1");
    await assert.rejects(w.bob.sdk.accept(vid, quick.terms), (e) => e.code === "escrow_retired");
    // The honest one is accepted.
    await w.bob.sdk.accept(quick.id, quick.terms);
  } finally { await w.close(); }
});

test("each writer has its own place: junk elsewhere is refused or ignored", async () => {
  const w = await world();
  try {
    const { sdk: msdk } = w.mk("mallory@z.test", "ma@people.test");
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });

    // The record refuses a write into someone else's place, and one straight under the id.
    await assert.rejects(msdk.post(writerPath(p.id, "bob@y.test"), "acceptance", { v: 1, id: p.id }), /policy/);
    await assert.rejects(msdk.post(`/agreements/${p.id}/`, "acceptance", { v: 1, id: p.id }), /policy/);
    assert.throws(() => w.chain.put(writerPath(p.id, PAYMASTER), "approved", { v: 2, id: p.id, held: false }, "mallory@z.test"), /policy/);

    // Under its own name a stranger may write anything; none of it counts.
    const at = writerPath(p.id, "mallory@z.test");
    await msdk.post(at, "proposal", { ...p.proposal, parties: { proposer: "mallory@z.test", acceptor: "bob@y.test" } });
    await msdk.post(at, "proposal2", p.proposal);
    await msdk.post(at, "acceptance", { v: 1, id: p.id });
    await msdk.post(at, "approved", { v: 2, id: p.id, held: false });
    await msdk.post(at, "paid", { v: 2, id: p.id, accepted: "acknowledged", late: false });
    await msdk.post(at, "opened", { v: 1, id: p.id, window_secs: 1 });
    await msdk.post(at, "ruling", { v: 1, id: p.id });
    await msdk.post(at, "adjudicator", { v: 1, id: p.id, from: JUDGE, to: "mallory@z.test" });
    await msdk.post(`${at}evidence/`, "ev_junk", { v: 1, id: p.id, kind: "dispute", by: "bob@y.test" });
    let st = await w.bob.sdk.status(p.id);
    assert.equal(st.stage, "proposed");
    assert.equal(st.proposal.parties.proposer, "alice@x.test");
    assert.equal(st.adjudicator, JUDGE);
    assert.deepEqual(st.evidence, []);
    assert.deepEqual(await msdk.mine(), [], "a copy of the proposal under another name makes nobody a party");

    // A party's own place holds only what that party may say.
    await w.bob.sdk.post(writerPath(p.id, "bob@y.test"), "ruling", { v: 1, id: p.id });
    await w.bob.sdk.post(writerPath(p.id, "bob@y.test"), "approved", { v: 2, id: p.id, held: false });
    await w.bob.sdk.post(evidencePath(p.id, "bob@y.test"), "ev_other", { v: 1, id: p.id, kind: "dispute", by: "alice@x.test" });
    st = await w.bob.sdk.status(p.id);
    assert.equal(st.ruling, null);
    assert.equal(st.approved, null);
    assert.equal(st.stage, "proposed");

    // And the right party is not blocked by any of it.
    await w.bob.sdk.accept(p.id, p.terms);
    assert.equal((await w.alice.sdk.status(p.id)).stage, "binding");

    // A different proposal cannot sit under this id: it hashes to another one.
    const other = { ...p.proposal, expires_at: p.proposal.expires_at + 1 };
    assert.notEqual(agreementId(other), p.id);
    await assert.rejects(w.bob.sdk.status("agr_x"), /bad_id/);
  } finally { await w.close(); }
});

test("a retried propose rebuilds the same payload, so the id does not move", async () => {
  const w = await world();
  try {
    const terms = TERMS; // expiry defaulted from the record's clock
    // The person has not approved the record-write grant yet: the first call stops at the consent card.
    const real = w.alice.sdk.obtainWarrants;
    let asked;
    w.alice.sdk.obtainWarrants = async (grants) => { asked = grants; throw new Error("needs approval"); };
    const err = await w.alice.sdk.propose(terms, { acceptor: "bob@y.test" }).catch((e) => e);
    assert.match(err.message, /needs approval/);
    assert.deepEqual(Object.keys(err.resume).sort(), ["expires_at", "salt"]);
    // Time passes on the record before the retry.
    w.chain.advance(500);
    w.alice.sdk.obtainWarrants = real;
    const p = await w.alice.sdk.propose(terms, { acceptor: "bob@y.test", ...err.resume });
    assert.equal(asked[0].audience, REPO, "what was asked for is the record-write grant");
    assert.equal(p.proposal.expires_at, err.resume.expires_at);
    await w.bob.sdk.accept(p.id, p.terms);
  } finally { await w.close(); }
});

test("public mode carries terms in the clear", async () => {
  const w = await world();
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test", mode: "public" });
    assert.equal(p.proposal.commitment, undefined);
    assert.equal(p.proposal.terms.price.amount, "50.00");
    await w.bob.sdk.accept(p.id); // no off-chain terms needed
  } finally { await w.close(); }
});

test("the record's clock: now() comes from /v1/head and fails closed; a pending entry has no time", async () => {
  const { DaemonChain } = await import("../index.mjs");
  const reply = (body, status = 200) => async () => new Response(JSON.stringify(body), { status });
  const urls = [];
  const chain = new DaemonChain({ daemon: "http://d.test", repo: REPO, http: async (u) => { urls.push(u); return reply({ block: 7, time: 1_765_000_000 })(); } });
  assert.equal(await chain.now(), 1_765_000_000);
  assert.match(urls[0], /^http:\/\/d\.test\/v1\/head\?repo=/);
  // No time, no answer: a caller must not be handed an invented "now".
  await assert.rejects(new DaemonChain({ daemon: "http://d.test", http: reply({ block: 7 }) }).now(), /no time/);
  await assert.rejects(new DaemonChain({ daemon: "http://d.test", http: reply({}, 503) }).now(), /503/);

  const view = (o) => new DaemonChain({ daemon: "http://d.test", http: reply(o) }).get("/p/", "x");
  const confirmed = await view({ path: "/p/", id: "x", value: {}, confirmed: true, block: 7, time: 1_765_000_000 });
  assert.equal(confirmed.block, 7);
  assert.equal(confirmed.time, 1_765_000_000);
  const pending = await view({ path: "/p/", id: "x", value: {}, confirmed: false, time: 1_765_000_000 });
  assert.equal(pending.time, null, "whatever the daemon says, an unconfirmed entry has no time");
  // Whose grant an entry was written under, when the writer acted for someone else.
  assert.equal(confirmed.grantor, null);
  const granted = await view({ path: "/p/", id: "x", value: {}, creator: "a+agent@x.test", grantor: "a@x.test", confirmed: true, block: 7, time: 1 });
  assert.deepEqual([granted.author, granted.grantor], ["a+agent@x.test", "a@x.test"]);
});

test("the same goal asked for again is the one already in flight", async () => {
  const w = await world();
  try {
    const first = w.alice.sdk.addGoal({ summary: "Get an article summarized" });
    const again = w.alice.sdk.addGoal({ summary: "  get an ARTICLE   summarized " });
    assert.equal(again.id, first.id);
    assert.equal(again.already, true);
    assert.equal(w.alice.sdk.listGoals().length, 1);
    w.alice.sdk.dropGoal(first.id);
    assert.notEqual(w.alice.sdk.addGoal({ summary: "Get an article summarized" }).id, first.id);
  } finally { await w.close(); }
});

test("propose refuses money it cannot read before writing anything", async () => {
  const w = await world();
  try {
    const before = w.chain.objects.length;
    await assert.rejects(
      w.alice.sdk.propose({ ...TERMS, fees: { paymaster: PAYMASTER, adjudicator: JUDGE } }, { acceptor: "bob@y.test" }),
      (e) => e.code === "bad_money" && /fees\.paymaster/.test(e.message),
    );
    await assert.rejects(w.alice.sdk.propose({ ...TERMS, price: { amount: "$3", currency: "USD" } }, { acceptor: "bob@y.test" }), (e) => e.code === "bad_money");
    assert.equal(w.chain.objects.length, before, "nothing written");
  } finally { await w.close(); }
});
