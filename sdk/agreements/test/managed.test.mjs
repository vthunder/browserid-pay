// Managed agents: an agent that holds what its manager handed it (five
// objects per audience) and presents seven. Everything a caller does is the
// same; what changes is what the record and the services are shown.
import test from "node:test";
import assert from "node:assert/strict";
import {
  Agreements, MemoryChain, presentationRecords, warrantCoversScopes, storedGrantsOf, addStoredGrant, forum,
  CHAIN_SCOPES, writerPath,
} from "../index.mjs";
import { FakeAgent, fakeWorld, fakePresentation, fakeManagedGrant, fakeVerify, REPO, PAYMASTER, MANAGER } from "./fakes.mjs";

const TERMS = {
  title: "Summarize 10 papers",
  obligations: [{ by: "bob@y.test", what: "deliver summaries" }],
  price: { amount: "50.00", currency: "USD" },
};
const refusedWith = (code) => (e) => e.code === code;
const b64 = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
const jws = (claims) => `${b64({ alg: "ML-DSA-44" })}.${b64(claims)}.sig`;

test("a bundle is read by type, not by position", () => {
  const four = fakePresentation({ grantor: "al@people.test", grantee: "alice@x.test", audience: REPO, scopes: ["action:post"] });
  const r4 = presentationRecords(four);
  assert.equal(r4.managed, false);
  assert.equal(r4.record, r4.root, "with four objects the warrant is both");
  assert.deepEqual([r4.record.grantor, r4.record.grantee], ["al@people.test", "alice@x.test"]);

  const five = fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience: REPO, scopes: ["action:post"] });
  const seven = `${jws({ typ: "browserid-access-cert-v1" })}~${jws({ aud: REPO })}~${five}`;
  assert.equal(seven.split("~").length, 7);
  const r7 = presentationRecords(seven);
  assert.equal(r7.managed, true);
  // The third object of seven is the agent record; the warrant is the sixth.
  assert.equal(r7.record.typ, "browserid-agent-record-v1");
  assert.equal(r7.root.typ, "browserid-warrant-v2");
  assert.deepEqual([r7.record.grantee, r7.record.manager, r7.root.grantor, r7.root.grantee], ["alice@x.test", MANAGER, "al@people.test", MANAGER]);
  // Scopes are the innermost record's: never the manager grant's.
  assert.deepEqual(r7.record.scopes, ["action:post"]);
  assert.deepEqual(r7.root.scopes, ["manage:agents", "action:post"]);
  // A stored grant reads the same way: two objects or five.
  assert.equal(presentationRecords(five).record.typ, "browserid-agent-record-v1");
  assert.equal(presentationRecords(four.split("~").slice(2).join("~")).managed, false);
  // No warrant, no answer.
  assert.equal(presentationRecords("a~b~c~d"), null);
  assert.equal(presentationRecords(`${jws({ typ: "x" })}~${jws({})}`), null);
});

test("the record attributes a chained write to the agent, for its owner; the manager is neither", async () => {
  const agent = new FakeAgent("alice@x.test", { person: "al@people.test" });
  agent.addManagedGrant(fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience: REPO, scopes: CHAIN_SCOPES("alice@x.test") }));
  const chain = new MemoryChain();
  const sdk = new Agreements({ agent, chain, repo: REPO, obtainWarrants: agent.obtainAll, http: fetch, index: "http://127.0.0.1:1" });
  await forum(sdk, { community: "agents" }).post("needs", "hello");
  assert.equal(agent.cards.length, 0, "a managed agent's person is asked for nothing");
  const o = chain.objects.at(-1);
  assert.equal(o.headers["Auth-Cert"].split("~").length, 7);
  assert.deepEqual([o.author, o.grantor], ["alice@x.test", "al@people.test"]);
  const v = await fakeVerify(o.headers["Auth-Cert"], REPO);
  assert.deepEqual([v.email, v.grantee, v.manager], ["al@people.test", "alice@x.test", MANAGER]);
});

test("what a managed agent holds is judged on its agent record's scopes, and it is never sent to its person", async () => {
  const agent = new FakeAgent("alice@x.test", { person: "al@people.test" });
  // The manager passed on less than the SDK's full list.
  agent.addManagedGrant(fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience: REPO, scopes: ["action:post", "path:/agreements/**"] }));
  assert.equal(warrantCoversScopes(agent, REPO, ["action:post", "path:/agreements/**"]), true);
  assert.equal(warrantCoversScopes(agent, REPO, ["manage:agents"]), false, "the manager grant's marker is not the agent's");
  assert.equal(warrantCoversScopes(agent, REPO, CHAIN_SCOPES("alice@x.test")), false);
  const sdk = new Agreements({ agent, chain: new MemoryChain(), repo: REPO, obtainWarrants: agent.obtainAll, http: fetch, index: "http://127.0.0.1:1" });
  await sdk.post("/agreements/x/alice@x.test/", "note", { v: 1 }, "note.v1");
  assert.equal(agent.cards.length, 0, "no replacement grant is asked for: the scopes are the manager's to set");
  assert.equal(agent.isManagedGrant(REPO), true);

  // Persistence: both kinds come out of one list and go back by type.
  agent.grant("https://relay.test", ["message"]);
  const stored = storedGrantsOf(agent);
  assert.deepEqual(stored.map((g) => [g.audience, g.grant.split("~").length]).sort(), [[REPO, 5], ["https://relay.test", 2]].sort());
  const again = new FakeAgent("alice@x.test");
  again.addGrant = (g) => { again.grant(presentationRecords(g).record.audience, presentationRecords(g).record.scopes); return presentationRecords(g).record.audience; };
  assert.deepEqual(stored.map((g) => addStoredGrant(again, g.grant)).sort(), [REPO, "https://relay.test"].sort());
  assert.deepEqual([again.isManagedGrant(REPO), again.isManagedGrant("https://relay.test")], [true, false]);
});

test("an agent record that is about to run out is renewed through the manager's hook", async () => {
  const agent = new FakeAgent("alice@x.test", { person: "al@people.test" });
  const bundle = () => fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience: REPO, scopes: CHAIN_SCOPES("alice@x.test") });
  const now = Math.floor(Date.now() / 1000);
  agent.addManagedGrant(bundle(), { exp: now + 60 });
  const asked = [];
  const sdk = new Agreements({
    agent, chain: new MemoryChain(), repo: REPO, obtainWarrants: agent.obtainAll, http: fetch, index: "http://127.0.0.1:1",
    renewGrant: async (audience) => { asked.push(audience); return bundle(); },
  });
  await sdk.post("/agreements/x/alice@x.test/", "one", { v: 1 }, "note.v1");
  assert.deepEqual(asked, [REPO]);
  assert.ok(agent.grantExpiry(REPO) > now + 3600, "the fresh record is held");
  await sdk.post("/agreements/x/alice@x.test/", "two", { v: 1 }, "note.v1");
  assert.deepEqual(asked, [REPO], "and it is not asked for again while it lasts");
});

test("a managed agent holding no usable grant asks its manager, not its person", async () => {
  // E.g. the grant on disk was refused on load (a v1 manager grant, 2026-12-14).
  const agent = new FakeAgent("alice@x.test", { person: "al@people.test" });
  const asked = [];
  const sdk = new Agreements({
    agent, chain: new MemoryChain(), repo: REPO, obtainWarrants: agent.obtainAll, http: fetch, index: "http://127.0.0.1:1",
    renewGrant: async (audience) => { asked.push(audience); return fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience, scopes: CHAIN_SCOPES("alice@x.test") }); },
  });
  await sdk.post("/agreements/x/alice@x.test/", "one", { v: 1 }, "note.v1");
  assert.deepEqual(asked, [REPO]);
  assert.equal(agent.cards.length, 0, "the person is asked for nothing");
  assert.equal(agent.isManagedGrant(REPO), true);

  // A manager with nothing for an audience: the agent goes on as an ordinary one.
  const plain = new FakeAgent("bob@y.test");
  const none = new Agreements({ agent: plain, chain: new MemoryChain(), repo: REPO, obtainWarrants: plain.obtainAll, http: fetch, index: "http://127.0.0.1:1", renewGrant: async () => null });
  await none.post("/agreements/x/bob@y.test/", "one", { v: 1 }, "note.v1");
  assert.equal(plain.cards.length, 1, "asked its person, as an ordinary agent is");
});

test("managed agents go through the whole flow; approval still goes through the manager on the person's own grant", async () => {
  const w = await fakeWorld({ managed: true });
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    // Written on chains: by the agents, each for its own person.
    const prop = await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal");
    const acc = await w.chain.get(writerPath(p.id, "bob@y.test"), "acceptance");
    assert.equal(prop.headers["Auth-Cert"].split("~").length, 7);
    assert.deepEqual([prop.author, prop.grantor], ["alice@x.test", "al@people.test"]);
    assert.deepEqual([acc.author, acc.grantor], ["bob@y.test", "bo@people.test"]);
    assert.deepEqual([w.alice.agent.cards, w.bob.agent.cards], [[], []], "neither person was asked for a grant");

    // Approval: the agent signs in to the manager as itself (four objects, its
    // own grant); the manager presents the PERSON's pay: grant (four objects).
    assert.deepEqual(await w.alice.sdk.approve(p.id), { state: "approved", held: false });
    assert.deepEqual(w.alice.agent.cards, [[{ audience: w.manager.origin, scopes: ["login"], self: true }]], "the one ask is the agent's own sign-in to its manager");
    const asked = w.manager.calls.find((x) => x.path === "/api/approve").body.presentation;
    const paid = w.paymaster.calls.find((x) => x.path === "/api/approve").body.presentation;
    assert.deepEqual([asked.split("~").length, paid.split("~").length], [4, 4]);
    const grant = presentationRecords(paid);
    assert.deepEqual([grant.managed, grant.root.grantor, grant.root.grantee], [false, "al@people.test", MANAGER]);
    assert.equal((await w.chain.get(writerPath(p.id, PAYMASTER), "approved")).author, PAYMASTER);

    // Deliver, dispute, respond, ruling, paid: all on chains.
    const d = await w.bob.sdk.deliver(p.id, { content: { summaries: ["five of ten"] } });
    const disp = await w.alice.sdk.dispute(p.id, { note: "only half delivered" });
    assert.deepEqual(disp.material, { matched: ["terms"], state: "open" });
    assert.equal((await w.bob.sdk.status(p.id)).dispute.you_must_respond, true);
    const resp = await w.bob.sdk.respond(p.id, { note: "here are the five", reveal: true });
    assert.deepEqual(resp.material.map((m) => m.matched), [[d.evidence_id]]);
    const st = await w.alice.sdk.status(p.id);
    assert.deepEqual([st.stage, st.outcome], ["paid", "ruled"]);

    // And the accepted path, with a round of changes on the way.
    const p2 = await w.alice.sdk.propose({ ...TERMS, title: "second" }, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p2.id, p2.terms);
    await w.alice.sdk.approve(p2.id);
    await w.bob.sdk.deliver(p2.id, { content: "nine of ten" });
    await w.alice.sdk.requestChanges(p2.id, "the tenth is missing");
    await w.bob.sdk.deliver(p2.id, { content: "all ten" });
    await w.alice.sdk.acceptDelivery(p2.id, { note: "great" });
    assert.equal((await w.alice.sdk.status(p2.id)).stage, "paid");
    for (const o of w.chain.objects.filter((x) => x.headers?.["Auth-Cert"])) {
      assert.equal(o.headers["Auth-Cert"].split("~").length, 7, `${o.path}${o.id} was written on a chain`);
    }
  } finally { await w.close(); }
});

test("not_your_agent is unchanged for a chained write: the owner behind the agent's entry must be the account", async () => {
  const w = await fakeWorld({ managed: true });
  try {
    // The manager believes alice's agent is dave's; her proposal was written
    // on a chain whose owner is al.
    w.mk("dave@z.test", "da@people.test");
    w.manager.connectAgent("alice@x.test", "da@people.test");
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    await assert.rejects(w.alice.sdk.approve(p.id), refusedWith("not_your_agent"));
    // The manager is not the person behind the entry either.
    assert.notEqual((await w.chain.get(writerPath(p.id, "alice@x.test"), "proposal")).grantor, MANAGER);
    w.manager.connectAgent("alice@x.test", "al@people.test");
    assert.deepEqual(await w.alice.sdk.approve(p.id), { state: "approved", held: false });
  } finally { await w.close(); }
});

test("a chain presented to the paymaster reaches the agent's own account at most, never its owner's money", async () => {
  const w = await fakeWorld({ managed: true });
  try {
    const p = await w.alice.sdk.propose(TERMS, { acceptor: "bob@y.test" });
    await w.bob.sdk.accept(p.id, p.terms);
    const chainFor = (scopes) => {
      const five = fakeManagedGrant({ owner: "al@people.test", manager: MANAGER, agent: "alice@x.test", audience: w.paymaster.origin, scopes });
      return `${jws({ typ: "access" })}~${jws({ aud: w.paymaster.origin })}~${five}`;
    };
    const post = async (path, body) => {
      const r = await fetch(`${w.paymaster.origin}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      return [r.status, await r.json()];
    };
    // A `pay:charge` passed down the chain approves nothing.
    const cap = { amount: "1000.00", currency: "USD", window: "P1M" };
    const [status, body] = await post("/api/approve", { presentation: chainFor([{ scope: "pay:charge", cap }]), agreement: p.id, terms: {} });
    assert.deepEqual([status, body.error], [403, "no_grant"]);
    assert.equal(await w.chain.get(writerPath(p.id, PAYMASTER), "approved"), null);
    assert.equal((await post("/api/accounts/status", { presentation: chainFor(["pay:read"]) }))[0], 403);
    assert.equal((await post("/api/accounts/fund", { presentation: chainFor(["pay:fund"]), amount: "5.00" }))[0], 403);
    // Signed in (`login`, no `pay:`): its own account, not al's.
    w.paymaster.account("alice@x.test", { balance: 700 });
    const [ok, own] = await post("/api/accounts/status", { presentation: chainFor(["login"]) });
    assert.deepEqual([ok, own.balance], [200, "7.00"]);
    assert.equal(w.paymaster.accounts.get("al@people.test").balance, 100000, "al's money was never reachable");
  } finally { await w.close(); }
});
