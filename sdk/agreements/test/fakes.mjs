// Test doubles: a fake agent (ML-DSA keys, self-made "presentations" that
// carry the identity in a parseable warrant), a fake verifier that reads them
// back, and in-process stand-ins for the paymaster, the adjudicator and the
// manager. Each stand-in serves the routes of docs/specs/agreement-v1.md with
// the same bodies, answers and refusal codes, and reads and writes the same
// MemoryChain the agents use, so a test meets what the real services give.
import { createServer } from "node:http";
import { randomBytes } from "node:crypto";
import { KeyPair } from "@browserid-ng/agent";
import {
  Agreements, MemoryChain, presentationRecords, CHAIN_SCOPES, agreementId, isAgreementId, writerPath, evidencePath, totalOf,
  commitment, combineParts, termsParts, termsCommitment, contentCommitment, generateSealingKey, open,
  isSealedRuling, openRuling, rulingKey, sealRuling,
} from "../index.mjs";

export const REPO = "sbo+raw://avail:turing:506/";
export const PAYMASTER = "paymaster@dsp.fyi", JUDGE = "judge@dsp.fyi", MANAGER = "manager@dsp.fyi", FUND = "fund@dsp.fyi";

const b64uJson = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
const jwsLike = (claims) => `${b64uJson({ alg: "ML-DSA-44" })}.${b64uJson(claims)}.sig`;
const minor = (s) => { const [a, b = ""] = String(s).split("."); return Number(a) * 100 + Number(b.padEnd(2, "0")); };
const fmtMinor = (m) => (m / 100).toFixed(2);

/** A four-part presentation in the fakes' own format: only the warrant says anything. */
export function fakePresentation({ grantor, grantee, audience, scopes }) {
  const warrant = jwsLike({ typ: "browserid-warrant-v2", grantor, grantee, audience, scopes });
  return `${jwsLike({ typ: "access" })}~${jwsLike({ aud: audience })}~${warrant}~${jwsLike({ typ: "config" })}`;
}

/**
 * The five objects a manager hands a managed agent, in the fakes' format:
 * `agent_record ~ manager_config_cert ~ registration ~ manager_grant ~
 * owner_config_cert`. The agent record carries `scopes`; the manager grant
 * carries them and `manage:agents`.
 */
export function fakeManagedGrant({ owner, manager, agent, audience, scopes }) {
  const record = jwsLike({ typ: "browserid-agent-record-v1", grantor: owner, manager, grantee: agent, audience, scopes });
  const registration = jwsLike({ typ: "browserid-agent-registration-v1", grantor: owner, manager, grantee: agent });
  const grant = jwsLike({ typ: "browserid-warrant-v2", grantor: owner, grantee: manager, audience, scopes: ["manage:agents", ...scopes] });
  const cert = () => jwsLike({ typ: "browserid-device-cert-v1" });
  return [record, cert(), registration, grant, cert()].join("~");
}

/**
 * Looks like a DeviceAgent to the SDK. `person` is whose grants the agent
 * acts under (default: itself). Every ask is recorded, so a test can assert
 * what the person would have been shown. `addManagedGrant` holds a manager's
 * five objects for an audience; presenting there is then seven objects.
 */
export class FakeAgent {
  constructor(email, { person } = {}) {
    this.email = email;
    this.person = person || email;
    this.deviceCert = jwsLike({ typ: "browserid-device-cert-v1", identities: [email] });
    this.grants = new Map(); // audience -> { scopes, grantor } | { managed: bundle, exp }
    this.cards = []; // one entry per consent card (bundled grants)
  }
  warrantedAudiences() { return [...this.grants.keys()]; }
  /** Mirrors DeviceAgent: the raw `warrant~config_cert` per audience, which is
   *  all the SDK has to read held scopes from. Managed grants are not here. */
  storedGrants() {
    return [...this.grants.entries()].filter(([, g]) => !g.managed).map(([audience, g]) => ({
      audience,
      grant: `${jwsLike({ typ: "browserid-warrant-v2", audience, scopes: g.scopes })}~${jwsLike({ typ: "config" })}`,
    }));
  }
  storedManagedGrants() {
    return [...this.grants.entries()].filter(([, g]) => g.managed).map(([audience, g]) => ({ audience, grant: g.managed }));
  }
  grant(audience, scopes, grantor = this.person) { this.grants.set(audience, { scopes, grantor }); }
  /** Mirrors DeviceAgent: one grant per audience, the latest wins. */
  addManagedGrant(bundle, { exp = Math.floor(Date.now() / 1000) + 86400 } = {}) {
    const r = presentationRecords(bundle);
    if (!r?.managed || r.record.grantee !== this.email) throw new Error("managed grant: not this agent's");
    this.grants.set(r.record.audience, { managed: bundle, exp });
    return r.record.audience;
  }
  isManagedGrant(audience) { return !!this.grants.get(audience)?.managed; }
  grantExpiry(audience) { return this.grants.get(audience)?.exp; }
  #presentation(audience) {
    const g = this.grants.get(audience);
    if (!g) { const e = new Error(`no warrant for ${audience}`); e.name = "NoWarrantError"; throw e; }
    if (g.managed) return `${jwsLike({ typ: "access" })}~${jwsLike({ aud: audience })}~${g.managed}`;
    return fakePresentation({ grantor: g.grantor, grantee: this.email, audience, scopes: g.scopes });
  }
  async assertionFor(audience) { return this.#presentation(audience); }
  async assertionWithAccessKey(audience) {
    const accessKey = KeyPair.generate();
    return { presentation: this.#presentation(audience), accessKey, accessCert: "cert" };
  }
  /** obtainWarrants hook: ONE card carrying every grant; auto-approve, record the card.
   *  A `self` ask is the agent signing in as itself: nobody's grant is behind it. */
  obtainAll = async (grants) => {
    this.cards.push(grants);
    for (const g of grants) this.grant(g.audience, g.scopes, g.self ? this.email : this.person);
  };
}

/**
 * Reads the fake presentation back, by type: `email` is the grantor (the root
 * grant's: with a chain, the owner), `grantee` the acting identity (the
 * innermost record's: with a chain, the agent), `manager` who passed the
 * grant on, and `scopes` the innermost record's.
 */
export async function fakeVerify(presentation, audience) {
  const r = presentationRecords(presentation);
  if (!r) return { ok: false, reason: "no warrant in the presentation" };
  if (r.record.audience !== audience) return { ok: false, reason: `audience ${r.record.audience} != ${audience}` };
  return { ok: true, email: r.root.grantor, grantee: r.record.grantee, manager: r.managed ? r.record.manager : null, scopes: r.record.scopes };
}

// ---- plumbing ------------------------------------------------------------------

/** One HTTP listener. `handle(req)` gets `{ method, path, query, body, form }` and returns `[status, json]` or `[status, html, "text/html"]`. */
async function listen(handle) {
  const calls = [];
  const srv = createServer(async (req, res) => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const raw = Buffer.concat(chunks).toString();
    const u = new URL(req.url, "http://x");
    const isForm = (req.headers["content-type"] || "").includes("x-www-form-urlencoded");
    let body = null;
    if (raw && !isForm) { try { body = JSON.parse(raw); } catch { body = null; } }
    const call = { method: req.method, url: req.url, path: u.pathname, query: u.searchParams, body, form: isForm ? new URLSearchParams(raw) : null };
    calls.push(call);
    let out;
    try { out = await handle(call); } catch (e) { out = [500, { error: "fake_failed", detail: String(e?.stack || e) }]; }
    const [status, payload, type = "application/json"] = out || [404, { error: "no_route" }];
    res.writeHead(status, { "content-type": type });
    res.end(type === "application/json" ? JSON.stringify(payload) : payload);
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  return { origin: `http://127.0.0.1:${srv.address().port}`, calls, close: () => new Promise((r) => srv.close(r)) };
}

const refuse = (status, error, detail = error) => [status, { error, detail }];

// What both services read off the record. Only entries at their writer's own
// place, attributed to that writer and naming this agreement, count.
async function readAgreement(chain, id) {
  const root = `/agreements/${id}/`;
  const proposal = (await chain.list(root)).find((o) => {
    const writer = o.path.slice(root.length, -1);
    return o.id === "proposal" && o.path === `${root}${writer}/` && o.author === writer
      && o.payload?.parties?.proposer === writer && agreementId(o.payload) === id;
  });
  if (!proposal) return null;
  const p = proposal.payload;
  const by = async (writer, oid) => {
    const o = await chain.get(writerPath(id, writer), oid);
    return o && o.author === writer && o.payload?.id === id ? o : null;
  };
  const acceptance = await by(p.parties.acceptor, "acceptance");
  const parties = [p.parties.proposer, p.parties.acceptor];
  const evidence = [];
  for (const w of parties) {
    const at = evidencePath(id, w);
    for (const o of await chain.list(at)) {
      if (o.path === at && o.author === w && o.payload?.id === id && o.payload?.by === w) evidence.push(o);
    }
  }
  evidence.sort((a, b) => a.block - b.block);
  const swap = await by(p.paymaster, "adjudicator");
  return {
    p, proposal, acceptance, parties, evidence, by,
    adjudicator: swap?.payload?.to || p.adjudicator,
    committed: await by(p.paymaster, "committed"),
    kind: (k) => evidence.filter((e) => e.payload.kind === k),
  };
}
/** The person behind an entry: whose grant it was written under, else its writer. */
const personBehind = (entry) => entry.grantor || entry.author;

// ---- the paymaster -------------------------------------------------------------

/**
 * `GET /.well-known/paymaster`, `POST /api/accounts/setup` + the setup form,
 * `POST /api/accounts/status`, `POST /api/commit`,
 * `POST /api/agreements/<id>/look`, `GET /api/agreements/<id>`.
 * `account(identity, { can_pay, can_be_paid })` stands in for `/admin/account`.
 */
export async function fakePaymaster(chain, { identity = PAYMASTER, fee = "0.50", ruling_window_secs = 21600, key = generateSealingKey() } = {}) {
  const accounts = new Map();   // identity -> { can_pay, can_be_paid }
  const agreements = new Map(); // id -> { state, outcome, dispute }
  const used = new Map();       // `${account}|${manager}` -> minor units committed
  const tokens = new Map();     // setup token -> account
  let listing;
  const account = (who, patch = {}) => { const a = { can_pay: false, can_be_paid: false, ...(accounts.get(who) || {}), ...patch }; accounts.set(who, a); return a; };

  // Who is calling: the grantor when the presentation carries `scope`, or the
  // identity itself when it is signed in as itself.
  const caller = async (presentation, scopes) => {
    const v = await fakeVerify(presentation || "", listing.origin);
    if (!v.ok) return null;
    // A managed agent's chain reaches no account but its own, and none at
    // all when a `pay:` scope was passed down it.
    if (v.manager) {
      const pays = (v.scopes || []).some((s) => String(typeof s === "string" ? s : s.scope).startsWith("pay:"));
      const login = (v.scopes || []).includes("login");
      return pays || !login ? null : { account: v.grantee, manager: null, entry: null, self: true };
    }
    const named = (want) => (v.scopes || []).find((s) => (typeof s === "string" ? s : s.scope) === want);
    const entry = scopes.map(named).find(Boolean);
    const self = !v.grantee || v.grantee === v.email;
    if (!entry && !self) return null;
    return { account: v.email, manager: entry ? v.grantee : null, entry: typeof entry === "object" ? entry : null, self: !entry };
  };

  async function commit({ presentation, agreement: id, terms }) {
    const done = agreements.get(id);
    // 1
    const who = await caller(presentation, ["pay:commit"]);
    const cap = who?.entry?.cap;
    if (!who || who.self || !cap?.amount) return refuse(403, "no_grant");
    if (done) return [200, { state: "committed" }]; // a repeat: the first result, nothing charged
    // 2
    const a = isAgreementId(id) ? await readAgreement(chain, id) : null;
    if (!a || !a.acceptance || a.acceptance.block < a.proposal.block || a.acceptance.time > a.p.expires_at) return refuse(409, "no_contract");
    const p = a.p;
    // 3
    if (p.paymaster !== identity) return refuse(409, "wrong_paymaster");
    // 4
    const payerEntry = p.roles.payer === p.parties.proposer ? a.proposal : a.acceptance;
    const payeeEntry = p.roles.payer === p.parties.proposer ? a.acceptance : a.proposal;
    if (personBehind(payerEntry) !== who.account) return refuse(403, "not_your_agent");
    // 5
    const money = p.mode === "public" ? termsParts(p.terms).money : terms?.money;
    if (!accounts.get(personBehind(payeeEntry))?.can_be_paid) return refuse(409, "payee_not_set_up");
    if (!accounts.get(a.adjudicator)?.can_be_paid) return refuse(409, "adjudicator_not_set_up");
    // 6
    if (p.mode !== "public" && (!money || combineParts(commitment(money), terms.rest_hash) !== p.commitment)) return refuse(409, "terms_mismatch");
    const total = totalOf(money);
    if (total > totalOf({ ...money, contribution: null }) && !accounts.get(money.contribution?.recipient)?.can_be_paid) return refuse(409, "recipient_not_set_up");
    if (minor(money.fees?.paymaster ?? "0") < minor(fee)) return refuse(409, "fee_too_low");
    if (money.price.currency !== "USD" || cap.currency !== "USD") return refuse(409, "unsupported_currency");
    // 7
    const key = `${who.account}|${who.manager}`;
    if (total > minor(cap.amount) - (used.get(key) || 0)) return refuse(403, "over_ceiling");
    // 8
    if (!accounts.get(who.account)?.can_pay) return refuse(402, "payment_failed");
    used.set(key, (used.get(key) || 0) + total);
    agreements.set(id, { state: "committed", outcome: null, dispute: null, price: minor(money.price.amount) });
    chain.put(writerPath(id, identity), "committed", { v: 1, id }, identity);
    return [200, { state: "committed" }];
  }

  // Read the agreement's entries in record order and act on what is there.
  async function look(id) {
    const e = agreements.get(id);
    if (e.state === "settled") return e;
    const a = await readAgreement(chain, id);
    const settle = (outcome) => { e.state = "settled"; e.outcome = outcome; chain.put(writerPath(id, identity), "settled", { v: 1, id, outcome }, identity); return e; };
    const ack = a.kind("acknowledgement").find((x) => x.payload.by === a.p.roles.payer && x.payload.ok !== false);
    const dispute = a.kind("dispute")[0];
    const ruling = dispute ? await a.by(a.adjudicator, "ruling") : null;
    const ruled = ruling && ruling.block > dispute.block ? ruling : null;
    if (ack && !(ruled && ruled.block < ack.block)) return settle("acknowledged");
    if (ruled) {
      // A sealed ruling says in public only who won: what to pay is in the
      // copy sealed to this paymaster. One it cannot carry out moves nothing,
      // and the agreement says why.
      try {
        const r = isSealedRuling(ruled.payload) ? openRuling(ruled.payload, id, "paymaster", key.secretKey) : ruled.payload;
        if (r.outcome === "split" && minor(r.split.payee) + minor(r.split.payer) !== e.price) throw Object.assign(new Error("the split does not add up"), { code: "ruling_does_not_add_up" });
        e.paid = r.outcome === "split" ? r.split : r.outcome === "payee" ? { payee: fmtMinor(e.price), payer: "0.00" } : { payee: "0.00", payer: fmtMinor(e.price) };
        delete e.refused;
        return settle("ruled");
      } catch (err) { e.refused = err.code || "ruling_invalid"; }
    }
    if (dispute) {
      e.state = "disputed"; e.dispute = dispute.time;
      // Both parties naming the same replacement, past the ruling window.
      const named = a.parties.map((w) => a.kind("replace_adjudicator").filter((x) => x.payload.by === w).map((x) => x.payload.adjudicator));
      const to = named[0].find((x) => named[1].includes(x));
      if (to && to !== a.adjudicator && (await chain.now()) > dispute.time + ruling_window_secs && accounts.get(to)?.can_be_paid) {
        chain.put(writerPath(id, identity), "adjudicator", { v: 1, id, from: a.adjudicator, to }, identity);
      }
    }
    return e;
  }

  const srv = await listen(async ({ method, path, query, body, form }) => {
    let m;
    if (method === "GET" && path === "/.well-known/paymaster") return [200, listing];
    if (method === "POST" && path === "/api/accounts/setup") {
      const who = await caller(body?.presentation, ["pay:setup"]);
      if (!who) return refuse(403, "no_grant");
      const t = randomBytes(8).toString("hex");
      tokens.set(t, who.account);
      return [200, { setup_url: `${listing.origin}/setup?t=${t}`, expires_in: 600 }];
    }
    if (path === "/setup") {
      const who = tokens.get(query.get("t"));
      if (!who) return [404, "<p>This link has been used or has expired.</p>", "text/html"];
      if (method === "GET") return [200, "<form method=post><input type=checkbox name=pay><input type=checkbox name=payout><button>Save</button></form>", "text/html"];
      tokens.delete(query.get("t"));
      account(who, { ...(form?.get("pay") === "on" ? { can_pay: true } : {}), ...(form?.get("payout") === "on" ? { can_be_paid: true } : {}) });
      return [200, "<p>Saved.</p>", "text/html"];
    }
    if (method === "POST" && path === "/api/accounts/status") {
      const who = await caller(body?.presentation, ["pay:commit", "pay:setup"]);
      if (!who) return refuse(403, "no_grant");
      const a = account(who.account);
      const cap = who.entry?.scope === "pay:commit" ? who.entry.cap : null;
      const spent = used.get(`${who.account}|${who.manager}`) || 0;
      return [200, { can_pay: a.can_pay, can_be_paid: a.can_be_paid, ceiling: cap ? { ...cap, used: (spent / 100).toFixed(2), resets_at: null } : null }];
    }
    if (method === "POST" && path === "/api/commit") return commit(body || {});
    if (method === "POST" && (m = /^\/api\/agreements\/([^/]+)\/look$/.exec(path))) {
      if (!agreements.has(m[1])) return refuse(404, "unknown_agreement");
      const e = await look(m[1]);
      return [200, { state: e.state, ...(e.refused ? { refused: e.refused } : {}) }];
    }
    if (method === "GET" && (m = /^\/api\/agreements\/([^/]+)$/.exec(path))) {
      const e = agreements.get(m[1]);
      return e ? [200, { id: m[1], state: e.state, outcome: e.outcome, ...(e.refused ? { refused: e.refused } : {}) }] : refuse(404, "unknown_agreement");
    }
  });
  listing = { v: 1, identity, origin: srv.origin, fee: { amount: fee, currency: "USD" }, currencies: ["USD"], ruling_window_secs, sealing_key: key.publicKey, sealing_scheme: "sealed-mlkem768-v1", conformance: "browserid-pay-paymaster-v2" };
  return { ...srv, identity, listing, account, accounts, agreements, key };
}

// ---- the adjudicator -----------------------------------------------------------

/**
 * `GET /.well-known/adjudicator`, `POST /api/material`, `POST /api/look`.
 * Opens and rules from the record as the real one does; the ruling itself is
 * canned (`ruling`) and goes on the record sealed, as the real one's does.
 * Set `rules = false` for an adjudicator that never rules; `spoil` (entry =>
 * entry) changes the entry before it is written.
 */
export async function fakeAdjudicator(chain, { identity = JUDGE, price = "5.00", response_window_secs = 300, key = generateSealingKey() } = {}) {
  const held = new Map(); // id -> { terms: bool, opened: Set of commitments whose content arrived }
  const self = {
    rules: true,
    ruling: { outcome: "split", split: { payee: "30.00", payer: "20.00" }, fee: "escrow", reasoning: "Half was delivered.", late_party: "none", partial: true },
    spoil: null,
  };
  let listing;
  const mine = (id) => { if (!held.has(id)) held.set(id, { terms: null, opened: new Set() }); return held.get(id); };

  async function look(id) {
    const a = isAgreementId(id) ? await readAgreement(chain, id) : null;
    if (!a || a.adjudicator !== identity) return "none";
    const h = mine(id);
    const at = writerPath(id, identity);
    if (await chain.get(at, "ruling")) return "ruled";
    let opened = await chain.get(at, "opened");
    const dispute = a.kind("dispute")[0];
    if (!opened) {
      const ready = a.acceptance && dispute && a.committed && (h.terms || a.p.mode === "public");
      if (!ready) return h.terms ? "waiting" : "none";
      chain.put(at, "opened", { v: 1, id, window_secs: response_window_secs }, identity);
      opened = await chain.get(at, "opened");
    }
    const against = a.parties.find((w) => w !== dispute.payload.by);
    const answered = a.kind("response").some((x) => x.payload.by === against);
    const now = await chain.now();
    if (!self.rules || !(answered || now > opened.time + opened.payload.window_secs)) return "open";
    // Sealed to the key in the paymaster's listing and, unless the proposal
    // is public, to the key both parties derive from the terms.
    const pay = await chain.get(`/providers/paymasters/${a.p.paymaster}/`, "listing");
    if (!pay?.payload?.sealing_key) return "open";
    const plain = { v: 2, id, salt: randomBytes(32).toString("base64url"), ...self.ruling };
    const partiesKey = a.p.mode === "public" ? undefined : rulingKey(id, h.terms)?.publicKey;
    const entry = sealRuling(plain, { through: now, opened: [...h.opened] }, { partiesKey, paymasterKey: pay.payload.sealing_key });
    chain.put(at, "ruling", self.spoil ? self.spoil(entry, { plain, partiesKey, paymasterKey: pay.payload.sealing_key }) : entry, identity);
    // Tell the paymaster, found through its listing on the record.
    if (pay?.payload?.origin) await fetch(`${pay.payload.origin}/api/agreements/${id}/look`, { method: "POST" }).catch(() => {});
    return "ruled";
  }

  const srv = await listen(async ({ method, path, body }) => {
    if (method === "GET" && path === "/.well-known/adjudicator") return [200, listing];
    if (method === "POST" && path === "/api/look") return [200, { state: await look(body?.agreement) }];
    if (method === "POST" && path === "/api/material") {
      const id = body?.agreement;
      if (!isAgreementId(id)) return refuse(400, "bad_request");
      let plain;
      try { plain = JSON.parse(open(body.sealed, key.secretKey).toString()); } catch { return refuse(400, "bad_request"); }
      const a = await readAgreement(chain, id);
      if (!a) return refuse(404, "no_agreement");
      if (a.adjudicator !== identity) return refuse(403, "wrong_adjudicator");
      const h = mine(id);
      let matched = [];
      if (plain.terms !== undefined) {
        if (a.p.mode !== "public" && termsCommitment(plain.terms) === a.p.commitment) { h.terms = plain.terms; matched = ["terms"]; }
      } else if (plain.content !== undefined) {
        const c = contentCommitment(plain.content);
        matched = a.evidence.filter((e) => ["delivery", "handoff"].includes(e.payload.kind) && e.payload.commitment === c).map((e) => e.id);
        if (matched.length) h.opened.add(c);
      }
      if (!matched.length) return refuse(422, "no_match");
      return [200, { matched, state: await look(id) }];
    }
  });
  listing = { v: 1, identity, origin: srv.origin, price: { amount: price, currency: "USD" }, sealing_key: key.publicKey, sealing_scheme: "sealed-mlkem768-v1", response_window_secs, conformance: "browserid-pay-adjudicator-v2" };
  return Object.assign(self, srv, { identity, listing, key, held });
}

// ---- the manager ---------------------------------------------------------------

/** The paymaster's refusal codes as a manager passes them on (agreement-v1, "The manager's route"). */
const FROM_PAYMASTER = { no_grant: "no_ceiling", wrong_paymaster: "unsupported_paymaster", payee_not_set_up: "counterparty_not_set_up", record_unavailable: "paymaster_unavailable", not_provisioned: "paymaster_unavailable" };

/**
 * agreement-v1, "The manager's route": `POST /api/agents/check`,
 * `POST /api/commit` and `POST /api/requests/poll`, each with the agent
 * signed in as itself. Applies that agent's limits (`paused`, `single_deal`
 * against the price, `min_reputation`); over `single_deal`, or over the
 * paymaster's ceiling, it asks the person: `answer(id, "allow" | "decline" |
 * "expire")` stands in for the person's answer. `connect` and `connectAgent`
 * stand in for the manager's own setup screens. `reputation(subject,
 * indexer)` answers a score; the default asks the indexer the limit names.
 */
export async function fakeManager(chain, { identity = MANAGER, paymaster, reputation } = {}) {
  const people = new Map(); // person -> the grant presentation they gave this manager
  const agents = new Map(); // agent -> { person, limits }
  const requests = new Map(); // id -> { agent, agreement, terms, kind, state, result }
  const committed = new Set(); // `${agent}|${agreement}`
  const score = reputation || (async (subject, indexer) => (await (await fetch(`${indexer}/v1/reputation?subject=${encodeURIComponent(subject)}`)).json()).score);
  const no = (status, error, fix = "agent") => [status, { ok: false, error, detail: error, fix }];
  const asked = (r) => [200, { ok: false, asked: r.id, error: r.kind, detail: `asked the person: ${r.kind}`, poll: `${srv.origin}/api/requests/poll`, interval: 0, expires_at: Math.floor(Date.now() / 1000) + 86400 }];
  const ask = (agent, agreement, terms, kind) => {
    const open = [...requests.values()].find((r) => r.agent === agent && r.agreement === agreement && r.state === "open");
    if (open) return open;
    const r = { id: requests.size + 1, agent, agreement, terms, kind, state: "open", result: null };
    requests.set(r.id, r);
    return r;
  };

  // The agent signed in as itself: no `pay:` scope, its own grant or `login`, never a chain.
  const signedIn = async (presentation) => {
    const v = await fakeVerify(presentation || "", srv.origin);
    const scopes = (v.scopes || []).map((x) => (typeof x === "string" ? x : x.scope));
    if (!v.ok || v.manager || scopes.some((x) => x.startsWith("pay:")) || (v.email !== v.grantee && !scopes.includes("login"))) return null;
    return v.grantee;
  };

  async function toPaymaster(person, agreement, terms) {
    const r = await fetch(`${paymaster}/api/commit`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ presentation: people.get(person), agreement, terms }) });
    const j = await r.json().catch(() => ({}));
    return r.ok ? [200, { ok: true, state: "committed", repeat: false }] : [r.status, { ok: false, error: FROM_PAYMASTER[j.error] || j.error, detail: j.detail, fix: "later" }];
  }

  const sharing = { share: false, shared: [], asked: 0 }; // the person's setting, and what agents sent
  const srv = await listen(async ({ method, path, body }) => {
    if (method !== "POST" || !["/api/agents/check", "/api/commit", "/api/requests/poll", "/api/deals/sharing", "/api/deals/share"].includes(path)) return;
    const who = await signedIn(body?.presentation);
    if (!who) return no(401, "not_signed_in");
    const a = agents.get(who);
    if (!a) return no(404, "unknown_agent");
    if (path === "/api/deals/sharing") { sharing.asked++; return [200, { ok: true, share: sharing.share }]; }
    if (path === "/api/deals/share") {
      if (!sharing.share) return no(403, "sharing_off", "owner");
      const { presentation, ...shared } = body;
      sharing.shared.push({ agent: who, ...shared });
      return [200, { ok: true }];
    }
    if (path === "/api/requests/poll") {
      const r = requests.get(body.id);
      if (!r || r.agent !== who) return no(404, "unknown_request");
      return [200, r.state === "open" ? { status: "open", expires_at: 0, interval: 0 } : r.state === "allowed" ? { status: "allowed", commit: r.result } : { status: r.state, detail: "No money moved." }];
    }
    const { limits, person } = a;
    const check = path === "/api/agents/check";
    const refuse = (status, error, fix) => (check ? [200, no(status, error, fix)[1]] : no(status, error, fix));
    if (limits.paused) return refuse(403, "paused", "owner");
    const money = check ? body.deal : body.terms?.money;
    const ag = check ? null : (isAgreementId(body.agreement) ? await readAgreement(chain, body.agreement) : null);
    const allowed = [...requests.values()].some((r) => r.agent === who && r.agreement === (check ? null : body.agreement) && r.state === "allowed");
    if (!check && committed.has(`${who}|${body.agreement}`)) return [200, { ok: true, state: "committed", repeat: true }];
    if (limits.min_reputation) {
      const other = check ? body.deal?.counterparty : ag?.parties.find((w) => w !== who);
      const s = other ? await score(other, limits.min_reputation.indexer).catch(() => null) : null;
      if (!(Number(s) >= limits.min_reputation.score)) return refuse(403, "reputation_below_minimum", "owner");
    }
    if (!allowed && limits.single_deal && minor(money?.price?.amount ?? "0") > minor(limits.single_deal)) {
      return asked(ask(who, check ? null : body.agreement, check ? null : body.terms, "over_limit"));
    }
    if (check) return [200, { ok: true, deal: { currency: money.price.currency, total: fmtMinor(totalOf(money)) } }];
    const [status, out] = await toPaymaster(person, body.agreement, body.terms);
    if (out.error === "over_ceiling") return asked(ask(who, body.agreement, body.terms, "over_ceiling"));
    if (out.ok) committed.add(`${who}|${body.agreement}`);
    return [status, out];
  });
  return {
    ...srv, identity, agents, requests, sharing,
    /** A person gives this manager their grant at the paymaster: `pay:setup` and `pay:commit` up to `cap`. */
    connect(person, cap = { amount: "1000.00", currency: "USD", window: "P1M" }) {
      people.set(person, fakePresentation({ grantor: person, grantee: identity, audience: paymaster, scopes: ["pay:setup", { scope: "pay:commit", cap }] }));
    },
    connectAgent(agent, person, limits = {}) { agents.set(agent, { person, limits }); },
    /** The person answers a request. Allowing one made at commit commits the deal there and then. */
    async answer(id, answer) {
      const r = requests.get(id);
      if (answer !== "allow") { r.state = answer === "decline" ? "declined" : "expired"; return; }
      r.state = "allowed";
      if (!r.agreement) return;
      const [, out] = await toPaymaster(agents.get(r.agent).person, r.agreement, r.terms);
      if (out.ok) committed.add(`${r.agent}|${r.agreement}`);
      r.result = out;
    },
  };
}

// ---- a whole world -------------------------------------------------------------

/**
 * A record, the three services with their listings on it, and two agents:
 * alice@x.test acting for al@people.test and bob@y.test for bo@people.test.
 * Both people can pay and be paid, and have connected their agent at the
 * manager with no limits. With `managed`, each agent is a managed agent: it
 * holds its manager's five objects for the record and writes on a chain.
 */
export async function fakeWorld({ windows, index = "http://127.0.0.1:1", managed = false } = {}) {
  const chain = new MemoryChain();
  const paymaster = await fakePaymaster(chain);
  const judge = await fakeAdjudicator(chain);
  const manager = await fakeManager(chain, { paymaster: paymaster.origin });
  const extra = [];
  chain.put("/sys/", "contribution", { recipient: FUND, suggested_percentage: 1.0 });
  chain.put(`/providers/paymasters/${PAYMASTER}/`, "listing", paymaster.listing, PAYMASTER);
  chain.put(`/providers/adjudicators/${JUDGE}/`, "listing", judge.listing, JUDGE);
  paymaster.account(JUDGE, { can_be_paid: true });
  paymaster.account(FUND, { can_be_paid: true });
  const mk = (email, person, limits = {}) => {
    const agent = new FakeAgent(email, { person });
    // A managed agent starts with what its manager handed it: the record-write
    // scopes, passed on from the person's grant to the manager.
    if (managed) agent.addManagedGrant(fakeManagedGrant({ owner: person, manager: MANAGER, agent: email, audience: REPO, scopes: CHAIN_SCOPES(email) }));
    paymaster.account(person, { can_pay: true, can_be_paid: true });
    manager.connect(person);
    manager.connectAgent(email, person, limits);
    // No indexer in tests: `mine()` falls back to scanning the record.
    const sdk = new Agreements({ agent, chain, repo: REPO, manager: manager.origin, obtainWarrants: agent.obtainAll, http: fetch, index, windows });
    return { agent, sdk };
  };
  return {
    chain, paymaster, judge, manager, mk,
    alice: mk("alice@x.test", "al@people.test"), bob: mk("bob@y.test", "bo@people.test"),
    /** A second adjudicator, listed and able to be paid. */
    async addAdjudicator(identity) {
      const j = await fakeAdjudicator(chain, { identity });
      chain.put(`/providers/adjudicators/${identity}/`, "listing", j.listing, identity);
      paymaster.account(identity, { can_be_paid: true });
      extra.push(j);
      return j;
    },
    close: () => Promise.all([paymaster, judge, manager, ...extra].map((s) => s.close())),
  };
}
