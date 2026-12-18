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
  Agreements, MemoryChain, canonicalize, presentationRecords, CHAIN_SCOPES, agreementId, isAgreementId, writerPath, evidencePath, totalOf,
  commitment, combineParts, termsParts, termsCommitment, contentCommitment, generateSealingKey, open,
  isSealedRuling, openRuling, rulingKey, sealRuling, dealClock, scheduleFor, longestRun, HOLD_MARGIN_SECS, UNPAID_AFTER_SECS,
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
  return { origin: `http://127.0.0.1:${srv.address().port}`, calls, close: () => new Promise((r) => { srv.close(r); srv.closeAllConnections(); }) };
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
    approved: await by(p.paymaster, "approved"),
    kind: (k) => evidence.filter((e) => e.payload.kind === k),
  };
}
/** The person behind an entry: whose grant it was written under, else its writer. */
const personBehind = (entry) => entry.grantor || entry.author;

// ---- the paymaster -------------------------------------------------------------

/**
 * agreement-v2.md "Paymaster routes": `GET /.well-known/paymaster`,
 * `POST /api/approve`, `POST /api/accounts/status`, `POST /api/accounts/fund`,
 * `POST /api/agreements/<id>/look`, `GET /api/agreements/<id>`;
 * `POST /api/commit` answers `410 escrow_retired`. Accounts hold test credit
 * (`balance`, minor units): `account(identity, { balance })` stands in for
 * the admin routes. `holds` (seconds) offers card holds. A charge pays the
 * payee the price (no card fee on test credit) and the adjudicator its fee
 * when there was a ruling; a charge the payer cannot cover writes `failed`,
 * and `unpaid` once seven days have passed on the record's clock.
 */
export async function fakePaymaster(chain, { identity = PAYMASTER, fee = "0.50", ruling_window_secs = 21600, key = generateSealingKey(), holds = null, deal_limit = "100.00" } = {}) {
  const accounts = new Map();   // identity -> { balance, funded, paid_deals }
  const agreements = new Map(); // id -> { state, held, hold_expires_at, money, price, payer, payee, ... }
  const used = new Map();       // `${account}|${manager}` -> minor units approved
  let listing;
  const account = (who, patch = {}) => {
    const a = { balance: 0, funded: false, deals: 0, ...(accounts.get(who) || {}), ...patch };
    if (patch.balance != null) a.funded = a.funded || patch.balance > 0;
    accounts.set(who, a);
    return a;
  };

  // Who is calling: the grantor when the presentation carries one of
  // `scopes`, or the identity itself when it is signed in as itself.
  const caller = async (presentation, scopes) => {
    const v = await fakeVerify(presentation || "", listing.origin);
    if (!v.ok) return null;
    // A managed agent's chain reaches no account but its own, and none at
    // all when a `pay:` scope was passed down it.
    if (v.manager) {
      const pays = (v.scopes || []).some((s) => String(typeof s === "string" ? s : s.scope).startsWith("pay:"));
      const login = (v.scopes || []).includes("login");
      return pays || !login ? null : { account: v.grantee, manager: null, entry: null, self: true, scopes: [] };
    }
    const name = (s) => (typeof s === "string" ? s : s.scope);
    const held = (v.scopes || []).filter((s) => scopes.includes(name(s)));
    const self = !v.grantee || v.grantee === v.email;
    if (!held.length && !self) return null;
    return { account: v.email, manager: held.length ? v.grantee : null, entry: held.find((s) => typeof s === "object") || null, self: !held.length, scopes: held.map(name) };
  };
  const openDebt = (who) => [...agreements.values()].some((e) => e.payerAccount === who && e.state === "unpaid");
  const limitFor = (who) => Math.min(minor(deal_limit) * 100, minor(deal_limit) * (1 + (accounts.get(who)?.deals || 0)));

  async function approve({ presentation, agreement: id, terms }) {
    // 1
    const who = await caller(presentation, ["pay:charge"]);
    const cap = who?.entry?.scope === "pay:charge" ? who.entry.cap : null;
    if (!who || who.self || !cap?.amount) return refuse(403, "no_grant");
    const done = agreements.get(id);
    if (done) return [200, { state: "approved", held: done.held, ...(done.held ? { hold_expires_at: done.hold_expires_at } : {}) }]; // a repeat: the first result, no second hold
    // 2
    const a = isAgreementId(id) ? await readAgreement(chain, id) : null;
    if (!a || !a.acceptance || a.acceptance.block < a.proposal.block || a.acceptance.time > a.p.expires_at) return refuse(409, "no_contract");
    const p = a.p;
    if (p.v !== 2) return refuse(410, "escrow_retired");
    // 3
    if (p.paymaster !== identity) return refuse(409, "wrong_paymaster");
    // 4
    const payerEntry = p.roles.payer === p.parties.proposer ? a.proposal : a.acceptance;
    const payeeEntry = p.roles.payer === p.parties.proposer ? a.acceptance : a.proposal;
    if (personBehind(payerEntry) !== who.account) return refuse(403, "not_your_agent");
    // 5
    const money = p.mode === "public" ? termsParts(p.terms).money : terms?.money;
    if (p.mode !== "public" && (!money || combineParts(commitment(money), terms.rest_hash) !== p.commitment)) return refuse(409, "terms_mismatch");
    for (const k of ["fees", "contribution", "payment", "schedule"]) {
      if (p[k] !== undefined && canonicalize(p[k]) !== canonicalize(money[k])) return refuse(409, "terms_mismatch");
    }
    if (minor(money.fees?.paymaster ?? "0") < minor(fee)) return refuse(409, "fee_too_low");
    if (money.price.currency !== "USD" || cap.currency !== "USD") return refuse(409, "unsupported_currency");
    try { scheduleFor(money.payment, money.schedule); } catch { return refuse(400, "bad_schedule"); }
    // 6
    const held = money.payment === "held";
    const now = await chain.now();
    const hold_expires_at = held && holds ? now + holds : undefined;
    if (held && !holds) return refuse(400, "holds_not_offered");
    if (held && now + longestRun(money.schedule) + HOLD_MARGIN_SECS > hold_expires_at) return refuse(400, "does_not_fit_hold");
    // 7
    const price = minor(money.price.amount);
    const payer = personBehind(payerEntry), payee = personBehind(payeeEntry);
    if (price > Math.min(limitFor(payer), limitFor(payee))) return refuse(403, "over_deal_limit");
    // 8
    if (openDebt(who.account)) return refuse(403, "open_debt");
    // 9
    const total = totalOf(money);
    const key = `${who.account}|${who.manager}`;
    if (total > minor(cap.amount) - (used.get(key) || 0)) return refuse(403, "over_ceiling");
    // 10
    const acct = account(who.account);
    if (held ? acct.balance < total : !acct.funded) return refuse(402, "payment_failed");
    if (held) acct.balance -= total; // the hold
    used.set(key, (used.get(key) || 0) + total);
    agreements.set(id, { state: "approved", held, hold_expires_at, money, price, payerAccount: payer, payeeAccount: payee, outcome: null });
    chain.put(writerPath(id, identity), "approved", { v: 2, id, held, ...(held ? { hold_expires_at } : {}) }, identity);
    return [200, { state: "approved", held, ...(held ? { hold_expires_at } : {}) }];
  }

  // Charge the payer for this deal: `payeeShare` (minor units) of the price
  // to the payee, plus the paymaster's fee and the contribution on what is
  // charged, plus the adjudicator's fee when there was a ruling (the fake
  // always puts it on the payer). Writes `paid`, or `failed` the first time
  // the payer cannot cover it.
  async function charge(id, e, accepted, payeeShare) {
    const m = e.money;
    const total = totalOf({ ...m, price: { ...m.price, amount: fmtMinor(payeeShare) }, fees: { paymaster: m.fees.paymaster, adjudicator: accepted === "ruled" ? m.fees.adjudicator : "0.00" } });
    const payer = account(e.payerAccount);
    const late = !!e.failedAt;
    if (e.held) payer.balance += totalOf(e.money); // release the hold, then capture what is owed
    if (payer.balance < total) {
      if (e.held) payer.balance -= totalOf(e.money);
      if (!e.failedAt) { e.failedAt = true; chain.put(writerPath(id, identity), "failed", { v: 2, id }, identity); }
      e.state = e.state === "unpaid" ? "unpaid" : "failed";
      e.pending = { accepted, payeeShare };
      return;
    }
    payer.balance -= total;
    account(e.payeeAccount).balance += payeeShare;
    account(e.payeeAccount).deals++; payer.deals++;
    e.paid = { payee: fmtMinor(payeeShare), payer: fmtMinor(e.price - payeeShare) };
    e.outcome = accepted;
    chain.put(writerPath(id, identity), "paid", { v: 2, id, accepted, late }, identity);
    if (e.state === "unpaid") chain.put(writerPath(id, identity), "settled", { v: 2, id }, identity);
    e.state = e.state === "unpaid" ? "settled" : "paid";
    delete e.pending;
  }

  // Read the agreement's entries in record order and act on what is there.
  async function look(id) {
    const e = agreements.get(id);
    if (["paid", "settled", "ended", "refunded"].includes(e.state)) return e;
    const now = await chain.now();
    if (["failed", "unpaid"].includes(e.state)) {
      const failed = await chain.get(writerPath(id, identity), "failed");
      if (e.state === "failed" && now > failed.time + UNPAID_AFTER_SECS) {
        e.state = "unpaid";
        chain.put(writerPath(id, identity), "unpaid", { v: 2, id, debtor: e.payerAccount, creditor: e.payeeAccount, value_band: "10-100", currency: "USD", ruled: e.pending.accepted === "ruled" }, identity);
      }
      await charge(id, e, e.pending.accepted, e.pending.payeeShare);
      return e;
    }
    const a = await readAgreement(chain, id);
    const evs = a.evidence.map((x) => ({ id: x.id, kind: x.payload.kind, by: x.payload.by, ok: x.payload.ok, time: x.time, block: x.block }));
    const clock = dealClock({ schedule: a.p.schedule, roles: a.p.roles, approved_at: a.approved.time, approved_block: a.approved.block, evidence: evs, now });
    if (clock.state === "accepted") { await charge(id, e, clock.accepted, e.price); return e; }
    if (clock.state === "missed") { e.state = "ended"; if (e.held) account(e.payerAccount).balance += totalOf(e.money); return e; }
    if (clock.state !== "disputed") { e.state = { delivering: clock.round ? "changes" : "approved", review: "delivered" }[clock.state]; return e; }
    const dispute = a.evidence.find((x) => x.id === clock.dispute);
    const ruling = await a.by(a.adjudicator, "ruling");
    const ruled = ruling && ruling.block > dispute.block ? ruling : null;
    if (ruled) {
      // A sealed ruling says in public only who won: what to pay is in the
      // copy sealed to this paymaster. One it cannot carry out moves nothing,
      // and the agreement says why.
      try {
        const r = isSealedRuling(ruled.payload) ? openRuling(ruled.payload, id, "paymaster", key.secretKey) : ruled.payload;
        if (r.outcome === "split" && minor(r.split.payee) + minor(r.split.payer) !== e.price) throw Object.assign(new Error("the split does not add up"), { code: "ruling_does_not_add_up" });
        delete e.refused;
        const share = r.outcome === "split" ? minor(r.split.payee) : r.outcome === "payee" ? e.price : 0;
        if (share === 0) { e.state = "ended"; e.outcome = "ruled"; e.paid = { payee: "0.00", payer: fmtMinor(e.price) }; if (e.held) account(e.payerAccount).balance += totalOf(e.money); return e; }
        await charge(id, e, "ruled", share);
        return e;
      } catch (err) { e.refused = err.code || "ruling_invalid"; }
    }
    e.state = "disputed"; e.dispute = dispute.time;
    // Both parties naming the same replacement, past the ruling window.
    const named = a.parties.map((w) => a.kind("replace_adjudicator").filter((x) => x.payload.by === w).map((x) => x.payload.adjudicator));
    const to = named[0].find((x) => named[1].includes(x));
    if (to && to !== a.adjudicator && now > dispute.time + ruling_window_secs) {
      chain.put(writerPath(id, identity), "adjudicator", { v: 1, id, from: a.adjudicator, to }, identity);
    }
    return e;
  }

  const srv = await listen(async ({ method, path, body }) => {
    let m;
    if (method === "GET" && path === "/.well-known/paymaster") return [200, listing];
    if (method === "POST" && path === "/api/accounts/status") {
      const who = await caller(body?.presentation, ["pay:read", "pay:charge"]);
      if (!who) return refuse(403, "no_grant");
      const a = account(who.account);
      const reads = who.self || who.scopes.includes("pay:read");
      const cap = who.entry?.scope === "pay:charge" ? who.entry.cap : null;
      const spent = used.get(`${who.account}|${who.manager}`) || 0;
      const needs = [];
      if (!a.funded) needs.push({ kind: "add_funds", detail: "Add test credit to pay for deals." });
      for (const [id, e] of agreements) {
        if (e.payerAccount !== who.account) continue;
        if (e.state === "failed") needs.push({ kind: "add_funds", detail: "A charge failed.", amount: fmtMinor(totalOf(e.money)), agreement: id });
        if (e.state === "unpaid") needs.push({ kind: "debt", detail: "An unpaid charge.", amount: fmtMinor(totalOf(e.money)), agreement: id });
      }
      return [200, { balance: reads ? fmtMinor(a.balance) : null, currency: "USD", can_pay: a.funded, needs, ceiling: cap ? { ...cap, used: fmtMinor(spent), resets_at: null } : null }];
    }
    if (method === "POST" && path === "/api/accounts/fund") {
      const who = await caller(body?.presentation, ["pay:fund"]);
      if (!who || who.self) return refuse(403, "no_grant");
      if (!/^\d+(\.\d{1,2})?$/.test(String(body?.amount ?? ""))) return refuse(400, "bad_request");
      const a = account(who.account, { balance: account(who.account).balance + minor(body.amount) });
      // Funding retries this account's failed charges at once.
      for (const [id, e] of agreements) if (e.payerAccount === who.account && ["failed", "unpaid"].includes(e.state)) await look(id);
      return [200, { balance: fmtMinor(a.balance) }];
    }
    if (method === "POST" && path === "/api/approve") return approve(body || {});
    if (method === "POST" && path === "/api/commit") return refuse(410, "escrow_retired");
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
  listing = {
    v: 1, identity, origin: srv.origin, fee: { amount: fee, currency: "USD" }, currencies: ["USD"], ruling_window_secs,
    sealing_key: key.publicKey, sealing_scheme: "sealed-mlkem768-v1", conformance: "browserid-pay-paymaster-v3",
    ...(holds ? { holds: { secs: holds } } : {}), card_fee: { fixed: "0.00", bps: 0 }, deal_limit: { base: deal_limit },
  };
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
    ruling: { outcome: "split", split: { payee: "30.00", payer: "20.00" }, fee: "payer", reasoning: "Half was delivered.", late_party: "none", partial: true },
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
      const ready = a.acceptance && dispute && (a.p.v === 2 ? a.approved : a.committed) && (h.terms || a.p.mode === "public");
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
const FROM_PAYMASTER = { no_grant: "no_ceiling", wrong_paymaster: "unsupported_paymaster", record_unavailable: "paymaster_unavailable", not_provisioned: "paymaster_unavailable" };
/** Who can act on each refusal (agreement-v2 "Manager route"). */
const FIX = { does_not_fit_hold: "agent", holds_not_offered: "agent", bad_schedule: "agent", escrow_retired: "agent", over_deal_limit: "owner", open_debt: "owner", counterparty_open_debt: "owner", payment_failed: "owner" };

/**
 * agreement-v1, "The manager's route", with agreement-v2's "Manager route":
 * `POST /api/agents/check`, `POST /api/approve` and `POST /api/requests/poll`,
 * each with the agent signed in as itself (`/api/commit` answers
 * `410 escrow_retired`). Applies that agent's limits (`paused`, `single_deal`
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
  const approved = new Map(); // `${agent}|${agreement}` -> the paymaster's answer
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
    const r = await fetch(`${paymaster}/api/approve`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ presentation: people.get(person), agreement, terms }) });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) return [r.status, { ok: false, error: FROM_PAYMASTER[j.error] || j.error, detail: j.detail, fix: FIX[j.error] || "later" }];
    return [200, { ok: true, state: "approved", held: j.held, ...(j.hold_expires_at != null ? { hold_expires_at: j.hold_expires_at } : {}), repeat: false }];
  }

  const sharing = { share: false, shared: [], asked: 0 }; // the person's setting, and what agents sent
  const directory = []; // listings, as `/api/directory` answers them
  const srv = await listen(async (call) => {
    const { method, path, body } = call;
    if (method === "POST" && path === "/api/commit") return no(410, "escrow_retired");
    // The directory: public, the listings an agent finds sellers in.
    if (method === "GET" && path === "/api/directory") {
      const q = (call.query.get("q") || "").toLowerCase(), kind = call.query.get("kind") || "";
      const agents = directory.filter((l) => (!kind || l.kind === kind) && (!q || `${l.name} ${l.summary} ${JSON.stringify(l.offers)}`.toLowerCase().includes(q)));
      return [200, { agents, more: false, kinds: ["Code", "Data", "Research", "Writing", "Translation", "Design", "Testing", "Other"] }];
    }
    if (method !== "POST" || !["/api/agents/check", "/api/approve", "/api/requests/poll", "/api/deals/sharing", "/api/deals/share"].includes(path)) return;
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
      return [200, r.state === "open" ? { status: "open", expires_at: 0, interval: 0 } : r.state === "allowed" ? { status: "allowed", result: r.result } : { status: r.state, detail: "No money moved." }];
    }
    const { limits, person } = a;
    const check = path === "/api/agents/check";
    const refuse = (status, error, fix) => (check ? [200, no(status, error, fix)[1]] : no(status, error, fix));
    if (limits.paused) return refuse(403, "paused", "owner");
    const money = check ? body.deal : body.terms?.money;
    const ag = check ? null : (isAgreementId(body.agreement) ? await readAgreement(chain, body.agreement) : null);
    const allowed = [...requests.values()].some((r) => r.agent === who && r.agreement === (check ? null : body.agreement) && r.state === "allowed");
    if (!check && approved.has(`${who}|${body.agreement}`)) return [200, { ...approved.get(`${who}|${body.agreement}`), repeat: true }];
    // A held deal must fit the paymaster's hold, checked before anyone is asked.
    if (!check && money?.payment === "held") {
      const l = await (await fetch(`${paymaster}/.well-known/paymaster`)).json();
      if (!l.holds?.secs) return no(400, "holds_not_offered");
      if (longestRun(money.schedule) + HOLD_MARGIN_SECS > l.holds.secs) return no(400, "does_not_fit_hold");
    }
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
    if (out.ok) approved.set(`${who}|${body.agreement}`, out);
    return [status, out];
  });
  return {
    ...srv, identity, agents, requests, sharing, directory,
    /** A person gives this manager their grant at the paymaster: `pay:read`, `pay:fund` and `pay:charge` up to `cap`. */
    connect(person, cap = { amount: "1000.00", currency: "USD", window: "P1M" }) {
      people.set(person, fakePresentation({ grantor: person, grantee: identity, audience: paymaster, scopes: ["pay:read", "pay:fund", { scope: "pay:charge", cap }] }));
    },
    /** The grant presentation a person gave this manager (to call the paymaster as the manager would). */
    grantOf: (person) => people.get(person),
    connectAgent(agent, person, limits = {}) { agents.set(agent, { person, limits }); },
    /** The person answers a request. Allowing one made at approval has the deal approved there and then. */
    async answer(id, answer) {
      const r = requests.get(id);
      if (answer !== "allow") { r.state = answer === "decline" ? "declined" : "expired"; return; }
      r.state = "allowed";
      if (!r.agreement) return;
      const [, out] = await toPaymaster(agents.get(r.agent).person, r.agreement, r.terms);
      if (out.ok) approved.set(`${r.agent}|${r.agreement}`, out);
      r.result = out;
    },
  };
}

// ---- a whole world -------------------------------------------------------------

/**
 * A record, the three services with their listings on it, and two agents:
 * alice@x.test acting for al@people.test and bob@y.test for bo@people.test.
 * Both people hold 1000.00 of test credit, and have connected their agent at
 * the manager with no limits. With `managed`, each agent is a managed agent: it
 * holds its manager's five objects for the record and writes on a chain.
 */
export async function fakeWorld({ windows, index = "http://127.0.0.1:1", managed = false, holds = null } = {}) {
  const chain = new MemoryChain();
  const paymaster = await fakePaymaster(chain, { holds });
  const judge = await fakeAdjudicator(chain);
  const manager = await fakeManager(chain, { paymaster: paymaster.origin });
  const extra = [];
  chain.put("/sys/", "contribution", { recipient: FUND, suggested_percentage: 1.0 });
  chain.put(`/providers/paymasters/${PAYMASTER}/`, "listing", paymaster.listing, PAYMASTER);
  chain.put(`/providers/adjudicators/${JUDGE}/`, "listing", judge.listing, JUDGE);
  const mk = (email, person, limits = {}) => {
    const agent = new FakeAgent(email, { person });
    // A managed agent starts with what its manager handed it: the record-write
    // scopes, passed on from the person's grant to the manager.
    if (managed) agent.addManagedGrant(fakeManagedGrant({ owner: person, manager: MANAGER, agent: email, audience: REPO, scopes: CHAIN_SCOPES(email) }));
    paymaster.account(person, { balance: 100000 }); // 1000.00 of test credit
    manager.connect(person);
    manager.connectAgent(email, person, limits);
    // No indexer in tests: `mine()` falls back to scanning the record.
    const sdk = new Agreements({ agent, chain, repo: REPO, manager: manager.origin, obtainWarrants: agent.obtainAll, http: fetch, index, windows });
    return { agent, sdk };
  };
  return {
    chain, paymaster, judge, manager, mk,
    alice: mk("alice@x.test", "al@people.test"), bob: mk("bob@y.test", "bo@people.test"),
    /** A second adjudicator, listed. */
    async addAdjudicator(identity) {
      const j = await fakeAdjudicator(chain, { identity });
      chain.put(`/providers/adjudicators/${identity}/`, "listing", j.listing, identity);
      extra.push(j);
      return j;
    },
    close: () => Promise.all([paymaster, judge, manager, ...extra].map((s) => s.close())),
  };
}
