// The reference manager. A STAND-IN for the real manager, which is not built
// yet: it exists so the whole flow can run in this repo, and it is not meant
// to be deployed.
//
// A manager does two things for a person.
//
// It connects their agents (managed agents, browserid-ng protocol §5). The
// person gives it one grant per audience their agents act at (the record, the
// relay), each carrying `manage:agents` beside the scopes to pass on. For
// each agent it registers the agent at the person's registry, signs an agent
// record per audience with its config key, and hands the agent the five
// objects to hold. The agent then acts on a chain of seven: it is the author
// of what it writes, the person is the grantor, and the manager is neither.
// The person can cut one agent off at their registry; the manager can retire
// a registration it made.
//
// It is the one party that asks a paymaster to approve a deal (agreement.v2:
// the buyer pays when the work is done, so approval charges nothing). The
// person gives it one more grant, at the paymaster (`pay:charge` with a cap,
// the ceiling; `pay:read`; and `pay:fund` on a test-credit paymaster). That
// grant is NOT passed on: an agent that wants a deal approved signs in here
// as itself and asks; the manager applies the agent's limits and, if they
// allow it, asks the paymaster under the person's grant and passes the
// answer back. It is shown the money part of the terms and the hash of the
// rest, never the rest.
//
// What stands in for what:
// - people, agents and limits live in memory (a real manager has accounts and
//   a settings page);
// - `connectPerson`, `connectAgent` and `fund` are called by the demo
//   directly (a real manager does them from its approval and settings
//   screens);
// - a scorecard is read from the indexer and its signature is not checked.
//
// HTTP: agreement-v2, "Manager route": `POST /api/agents/check`,
// `POST /api/approve` and `POST /api/requests/poll`, with that section's
// answers and refusal names; `POST /api/commit` answers `410 escrow_retired`.
// Over the agent's `single_deal`, or over the paymaster's ceiling, it asks
// the person: `answer(id, "allow" | "decline")` stands in for the person's
// answer (a real manager has a page for it). `check` here never asks; it
// answers what approve would.
// `POST /api/grants { presentation }` → `{ grants: [{ audience, grant }] }`:
// the calling agent's managed grants, each with a fresh agent record (a
// record lasts a day). All take the agent signed in as itself. `GET /healthz`.
import { createServer } from "node:http";
import { DeviceAgent, AgentManager, MANAGE_AGENTS } from "@browserid-ng/agent";
import { presentationRecords, agreementId, isAgreementId, writerPath, termsParts, totalOf } from "@browserid-ng/agreements";

const minor = (s) => { const [a, b = ""] = String(s).split("."); return Number(a) * 100 + Number(b.padEnd(2, "0")); };
const trim = (u) => String(u).replace(/\/+$/, "");
const fmt = (m) => `${Math.floor(m / 100)}.${String(m % 100).padStart(2, "0")}`;
/** An error in the manager's route: `[status, { ok: false, error, detail, fix }]`. */
const no = (status, error, fix, detail) => [status, { ok: false, error, detail, fix }];

async function postJson(url, body) {
  const r = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  return { status: r.status, ok: r.ok, body: await r.json().catch(() => ({})) };
}

export class ReferenceManager {
  /**
   * @param {object} o
   * @param {string} o.idp       demo-idp origin: issues this manager's identity, the way the demo provisions agents
   * @param {string} o.identity  the manager's record identity (the grantee of every person's grant)
   * @param {object} o.chain     { get, list } — the record, to read the agreement an agent asks about
   * @param {function} o.verify  async (presentation, audience) => { ok, email, grantee }
   */
  static async create({ idp, identity, chain, verify }) {
    // `config`: also the config cert and key a manager signs agent records with.
    const r = await postJson(`${idp}/demo/credential`, { identity, config: true });
    if (!r.ok) throw new Error(`manager credential: ${r.status} ${JSON.stringify(r.body)}`);
    return new ReferenceManager({ credential: r.body, chain, verify });
  }

  constructor({ credential, chain, verify }) {
    const c = credential;
    this.credential = { device_key: c.device_key, agent_device_cert: c.agent_device_cert, idp: c.idp, identity: c.identity };
    this.email = c.identity;
    this.holder = c.holder; // a person's grant is bound to this holder
    this.chain = chain;
    this.verify = verify;
    // The protocol's manager: registers agents and signs their records.
    this.records = new AgentManager({ authCert: c.agent_device_cert, authKey: c.device_key, configCert: c.config_cert, configKey: c.config_key });
    this.people = new Map(); // person -> Map(paymaster origin -> DeviceAgent holding that person's grant)
    this.agents = new Map(); // agent identity -> { person, limits, holder?, registrations? }
    this.requests = new Map(); // id -> { agent, agreement, terms, kind, state, result, expires_at }
    this.onAsked = null; // (request) => void: the demo answering for the person
    this.server = null;
    this.origin = null;
  }

  // ---- setup: what the demo calls directly ---------------------------------------

  /**
   * A paymaster picked by identity: its listing on the record gives the
   * origin, and the document that origin serves at `/.well-known/paymaster`
   * must name the same identity and origin.
   */
  async paymaster(identity) {
    const o = await this.chain.get(`/providers/paymasters/${identity}/`, "listing");
    const listing = o?.payload;
    if (listing?.identity !== identity || !listing.origin) throw new Error(`${identity} has no paymaster listing on the record`);
    const doc = await fetch(`${trim(listing.origin)}/.well-known/paymaster`).then((r) => (r.ok ? r.json() : null)).catch(() => null);
    if (!doc || doc.identity !== identity || trim(doc.origin) !== trim(listing.origin)) throw new Error(`${listing.origin}/.well-known/paymaster does not agree with the listing of ${identity}`);
    return { ...listing, origin: trim(listing.origin) };
  }

  /**
   * Store the grant a person gave this manager at a paymaster (`pair` is the
   * `warrant~config_cert` the wallet returned). One grant per person and
   * paymaster; a later one replaces it.
   */
  connectPerson(person, pair) {
    // Each grant gets its own holder of this manager's credential: a
    // DeviceAgent keeps one warrant per audience, and two people's grants
    // share the paymaster's origin as audience.
    const agent = new DeviceAgent(this.credential);
    const audience = trim(agent.addGrant(pair));
    if (!this.people.has(person)) this.people.set(person, new Map());
    this.people.get(person).set(audience, agent);
    return audience;
  }

  /**
   * Store a grant a person gave this manager to pass on (`pair` is the
   * `warrant~config_cert` the wallet returned): it carries `manage:agents`
   * beside the scopes the person's agents may be given at that audience.
   * Returns `{ grantor, audience }`.
   */
  connectManagerGrant(pair) {
    return this.records.addGrant(pair);
  }

  /** The manager grants `person` gave: `[{ audience, claims }]`. */
  #managerGrants(person) {
    return this.records.grants().filter((g) => g.grantor === person).map((g) => ({ audience: g.audience, claims: presentationRecords(g.grant).root }));
  }

  /**
   * Connect one of a person's agents, with its limits:
   * `{ single_deal?: "25.00" (the largest price without asking), min_reputation?: { indexer, score }, paused?: true }`.
   * Calling it again replaces the limits and keeps the registration.
   */
  connectAgent(agent, person, limits = {}) {
    this.agents.set(agent, { ...(this.agents.get(agent)?.person === person ? this.agents.get(agent) : {}), person, limits });
  }

  /**
   * Register a connected agent at its person's registry (the host of each
   * manager grant's `status.uri`), so it can be handed managed grants.
   * `holder` is the agent's holder: its agent records are bound to it.
   * One registration serves every grant on the same status list; asking
   * again returns the same one. Refused (`agent_revoked`) once the person has
   * cut the agent off or this manager has retired it.
   */
  async registerAgent(agent, holder) {
    const known = this.agents.get(agent);
    if (!known) throw new Error(`${agent} is not connected here`);
    const registrations = new Map(); // audience -> registration
    for (const { audience, claims } of this.#managerGrants(known.person)) {
      registrations.set(audience, await this.records.register(new URL(claims.status.uri).origin, audience, agent, { grantor: known.person }));
    }
    if (!registrations.size) throw new Error(`${known.person} has given this manager no grant to pass on`);
    Object.assign(known, { holder, registrations });
  }

  /**
   * The managed grants of a registered agent, each with a fresh agent record:
   * `[{ audience, grant }]`, `grant` being the five objects the agent holds
   * (`DeviceAgent.addManagedGrant`). The record passes on the person's scopes
   * for that audience, without `manage:agents` and without the places that
   * belong to the person's other agents (`path:/u/<another agent>/**`).
   */
  grantsFor(agent) {
    const known = this.agents.get(agent);
    if (!known?.registrations) return [];
    const own = (s) => { const m = /^path:\/u\/([^/]+)\//.exec(s); return !m || m[1] === agent; };
    return [...known.registrations].map(([audience, registration]) => {
      const { claims } = this.#managerGrants(known.person).find((g) => g.audience === audience);
      const scopes = claims.scopes.filter((s) => { const name = typeof s === "string" ? s : s.scope; return name !== MANAGE_AGENTS && own(name); });
      const record = this.records.signRecord({ audience, agentIdentity: agent, holder: known.holder, scopes, registration });
      return { audience, grant: this.records.bundleFor({ audience, record, registration }) };
    });
  }

  /** Retire an agent's registration: final, at every audience. */
  async retireAgent(agent) {
    const known = this.agents.get(agent);
    for (const { claims } of this.#managerGrants(known.person).slice(0, 1)) {
      await this.records.retire(new URL(claims.status.uri).origin, { grantor: known.person, agent });
    }
    delete known.registrations;
  }

  /**
   * The agent a sign-in to this manager is from, or null: signed in as
   * itself (agreement-v1), so no `pay:` scope, its own grant or `login`, and
   * never a managed agent's chain.
   */
  async #signedIn(presentation) {
    const v = await this.verify(presentation || "", this.origin).catch(() => null);
    if (!v?.ok || v.manager) return null;
    const scopes = (v.scopes || []).map((x) => (typeof x === "string" ? x : x?.scope));
    if (scopes.some((x) => String(x).startsWith("pay:"))) return null;
    const grantee = v.grantee || v.email;
    return grantee === v.email || scopes.includes("login") ? grantee : null;
  }

  /** The presentation of `person`'s grant for the paymaster at `origin`, or null when there is none. */
  async #grant(person, origin) {
    const agent = this.people.get(person)?.get(trim(origin));
    return agent ? agent.assertionFor(trim(origin)) : null;
  }

  /**
   * Add test credit to a person's account (`POST /api/accounts/fund`, needs
   * `pay:fund`; test-credit paymasters only). Accounts are made on first use.
   * Funding also retries the account's failed charges. Returns `{ balance }`.
   */
  async fund(person, paymasterOrigin, amount) {
    const origin = trim(paymasterOrigin);
    const presentation = await this.#grant(person, origin);
    if (!presentation) throw new Error(`${person} has given no grant for ${origin}`);
    const r = await postJson(`${origin}/api/accounts/fund`, { presentation, amount });
    if (!r.ok) throw new Error(`fund for ${person}: ${r.status} ${JSON.stringify(r.body)}`);
    return r.body;
  }

  /** `POST /api/accounts/status` under the person's grant → `{ balance, currency, can_pay, needs, ceiling }`. */
  async accountStatus(person, paymasterOrigin) {
    const origin = trim(paymasterOrigin);
    const presentation = await this.#grant(person, origin);
    if (!presentation) throw new Error(`${person} has given no grant for ${origin}`);
    const r = await postJson(`${origin}/api/accounts/status`, { presentation });
    if (!r.ok) throw new Error(`status for ${person}: ${r.status} ${JSON.stringify(r.body)}`);
    return r.body;
  }

  // ---- approving: what an agent asks for ------------------------------------------

  /** The proposal that opens `id`, read from the record: at its proposer's place, hashing to the id. */
  async #proposal(id) {
    if (!isAgreementId(id)) return null;
    const root = `/agreements/${id}/`;
    for (const o of (await this.chain.list(root)).filter((x) => x.id === "proposal")) {
      const full = o.payload && typeof o.payload === "object" ? o : await this.chain.get(o.path, o.id);
      const p = full?.payload;
      if (p?.parties?.proposer && full.path === writerPath(id, p.parties.proposer) && full.author === p.parties.proposer && agreementId(p) === id) return p;
    }
    return null;
  }

  // The paymaster's refusal codes, as the manager's route names them.
  static FROM_PAYMASTER = {
    no_grant: ["no_ceiling", 403, "owner"], wrong_paymaster: ["unsupported_paymaster", 400, "agent"],
    payment_failed: ["payment_failed", 402, "owner"],
    record_unavailable: ["paymaster_unavailable", 503, "later"], not_your_agent: ["not_your_agent", 403, "agent"],
    no_contract: ["no_contract", 409, "agent"], unsupported_currency: ["unsupported_currency", 400, "agent"],
    fee_too_low: ["fee_too_low", 400, "agent"], terms_mismatch: ["terms_mismatch", 400, "agent"], bad_request: ["bad_request", 400, "agent"],
    // agreement.v2
    escrow_retired: ["escrow_retired", 410, "agent"], bad_schedule: ["bad_schedule", 400, "agent"],
    holds_not_offered: ["holds_not_offered", 400, "agent"], does_not_fit_hold: ["does_not_fit_hold", 400, "agent"],
    over_deal_limit: ["over_deal_limit", 403, "owner"], open_debt: ["open_debt", 403, "owner"],
  };

  /** Ask the paymaster under the person's grant: `[status, body]` in the manager's route's shape. */
  async #toPaymaster(person, p, agreement, terms) {
    let pay;
    try { pay = await this.paymaster(p.paymaster); } catch (e) { return no(400, "unsupported_paymaster", "agent", e.message); }
    const grant = await this.#grant(person, pay.origin);
    if (!grant) return no(403, "no_ceiling", "owner", `${person} has given no grant for ${pay.origin}`);
    const r = await postJson(`${pay.origin}/api/approve`, { presentation: grant, agreement, terms }).catch(() => null);
    if (!r) return no(503, "paymaster_unreachable", "later", `${pay.origin} did not answer`);
    if (r.ok) return [200, { ok: true, state: "approved", held: !!r.body.held, ...(r.body.hold_expires_at != null ? { hold_expires_at: r.body.hold_expires_at } : {}), repeat: false }];
    if (r.body?.error === "over_ceiling") return [409, { ok: false, error: "over_ceiling", detail: r.body.detail }];
    const [error, status, fix] = ReferenceManager.FROM_PAYMASTER[r.body?.error] || ["paymaster_error", 502, "later"];
    return no(status, error, fix, r.body?.detail || r.body?.error || `paymaster answered ${r.status}`);
  }

  /** Put a deal to the person: the open request for it, or a new one. */
  #ask(agent, agreement, terms, kind, detail) {
    let r = [...this.requests.values()].find((x) => x.agent === agent && x.agreement === agreement && x.state === "open");
    if (!r) {
      r = { id: this.requests.size + 1, agent, agreement, terms, kind, detail, state: "open", result: null, expires_at: Math.floor(Date.now() / 1000) + 86400 };
      this.requests.set(r.id, r);
      queueMicrotask(() => this.onAsked?.(r));
    }
    return [200, { ok: false, asked: r.id, error: r.kind, detail: r.detail, poll: `${this.origin}/api/requests/poll`, interval: 1, expires_at: r.expires_at }];
  }

  /**
   * The person's answer to a request. Allowing one has the deal approved at
   * the paymaster there and then, past the limit that raised it; `poll` says
   * what that came to.
   */
  async answer(id, answer) {
    const r = this.requests.get(id);
    if (!r || r.state !== "open") throw new Error(`no open request ${id}`);
    if (answer !== "allow") { r.state = "declined"; return r; }
    const known = this.agents.get(r.agent);
    const p = await this.#proposal(r.agreement).catch(() => null);
    const [, body] = p ? await this.#toPaymaster(known.person, p, r.agreement, r.terms) : no(409, "no_contract", "agent", "no such proposal on the record");
    Object.assign(r, { state: "allowed", result: body.error === "over_ceiling" ? { ok: false, error: "over_ceiling", detail: body.detail, fix: "owner" } : body });
    return r;
  }

  /** The agent's limits, applied to the deal: null, or the refusal or the ask. */
  async #limits(who, known, p, agreement, terms, money) {
    const { limits } = known;
    if (limits.paused) return no(403, "paused", "owner", `${who} is paused`);
    if (limits.min_reputation) {
      const { indexer, score: min } = limits.min_reputation;
      // At approve, the other party on the record; at check, the deal's counterparty.
      const other = p ? [p.parties.proposer, p.parties.acceptor].find((x) => x !== who) : agreement ? null : money?.counterparty;
      const card = other
        ? await fetch(`${trim(indexer)}/v1/reputation?subject=${encodeURIComponent(other)}`).then((r) => (r.ok ? r.json() : null)).catch(() => null)
        : null;
      if (!(Number(card?.score) >= min)) {
        return no(403, "reputation_below_minimum", "owner", card ? `${other} is rated ${card.score} at ${indexer}; ${who} needs ${min}` : `no scorecard for the other party at ${indexer}`);
      }
    }
    const allowed = [...this.requests.values()].some((r) => r.agent === who && r.agreement === agreement && r.state === "allowed");
    if (limits.single_deal != null && !allowed) {
      const price = money?.price?.amount;
      if (price == null || minor(price) > minor(limits.single_deal)) {
        return agreement ? this.#ask(who, agreement, terms, "over_limit", `${price} is over ${who}'s largest single deal, ${limits.single_deal}: its person has been asked`) : null;
      }
    }
    return null;
  }

  /** `POST /api/agents/check`: before signing. Here it never asks; always 200 once the caller is known. */
  async check({ presentation, deal } = {}) {
    const who = await this.#signedIn(presentation);
    if (!who) return no(401, "not_signed_in", "agent", "sign in to this manager as the agent itself");
    const known = this.agents.get(who);
    if (!known) return no(404, "unknown_agent", "agent", `${who} is not connected here`);
    if (!deal?.price?.amount) return [200, no(400, "bad_request", "agent", "deal.price is missing")[1]];
    const refused = await this.#limits(who, known, null, null, null, deal);
    if (refused) return [200, refused[1]];
    let total = null;
    try { total = totalOf({ ...deal, contribution: deal.contribution || { percentage: 0 } }); } catch {}
    return [200, { ok: true, deal: { currency: deal.price.currency, price: deal.price.amount, paymaster_fee: deal.fees?.paymaster, adjudicator_fee: deal.fees?.adjudicator, total: total == null ? null : fmt(total) } }];
  }

  /** `POST /api/commit`: escrow is retired. */
  async commit() {
    return no(410, "escrow_retired", "agent", "escrow is retired: ask POST /api/approve (agreement.v2, paid at completion)");
  }

  /** `POST /api/approve`: returns `[status, body]`. */
  async approve({ presentation, agreement, terms } = {}) {
    // The agent signed in as itself: the acting identity is what counts.
    const who = await this.#signedIn(presentation);
    if (!who) return no(401, "not_signed_in", "agent", "sign in to this manager as the agent itself");
    const known = this.agents.get(who);
    if (!known) return no(404, "unknown_agent", "agent", `${who} is not connected here`);
    // Allowed by the person: what that came to.
    const done = [...this.requests.values()].find((r) => r.agent === who && r.agreement === agreement && r.state === "allowed" && r.result?.ok);
    if (done) return [200, { ...done.result, repeat: true }];

    // The agreement is read from the record. Whether it is a deal at all is
    // the paymaster's to check; here it gives the other party and the paymaster.
    const p = await this.#proposal(agreement).catch(() => null);
    if (p && p.v !== 2) return this.commit();
    const money = p?.mode === "public" ? termsParts(p.terms).money : terms?.money;
    const refused = await this.#limits(who, known, p, agreement, terms, money);
    if (refused) return refused;
    if (!p) return no(409, "no_contract", "agent", "no such proposal on the record");
    const out = await this.#toPaymaster(known.person, p, agreement, terms);
    if (out[1].error === "over_ceiling") return this.#ask(who, agreement, terms, "over_ceiling", `over what is left of ${known.person}'s ceiling at the paymaster: its person has been asked`);
    return out;
  }

  /** `POST /api/requests/poll`: the caller's own requests only. */
  async poll({ presentation, id } = {}) {
    const who = await this.#signedIn(presentation);
    if (!who) return no(401, "not_signed_in", "agent", "sign in to this manager as the agent itself");
    if (!this.agents.has(who)) return no(404, "unknown_agent", "agent", `${who} is not connected here`);
    const r = this.requests.get(id);
    if (!r || r.agent !== who) return no(404, "unknown_request", "agent", "this agent has no request of that number");
    if (r.state === "open") return [200, { status: "open", expires_at: r.expires_at, interval: 1 }];
    if (r.state === "allowed") return [200, { status: "allowed", result: r.result }];
    return [200, { status: r.state, detail: "Nothing was approved." }];
  }

  async listen(port = 0) {
    this.server = createServer(async (req, res) => {
      const json = (code, obj) => { res.writeHead(code, { "content-type": "application/json" }); res.end(JSON.stringify(obj)); };
      const u = new URL(req.url, "http://x");
      if (req.method === "GET" && u.pathname === "/healthz") return json(200, { ok: true });
      const routes = { "/api/approve": "approve", "/api/commit": "commit", "/api/agents/check": "check", "/api/requests/poll": "poll" };
      if (req.method === "POST" && (routes[u.pathname] || u.pathname === "/api/grants")) {
        const chunks = [];
        for await (const c of req) chunks.push(c);
        let body;
        try { body = JSON.parse(Buffer.concat(chunks).toString()); } catch { return json(...no(400, "bad_request", "agent", "body is not JSON")); }
        try {
          if (routes[u.pathname]) return json(...(await this[routes[u.pathname]](body)));
          const who = await this.#signedIn(body.presentation);
          if (!who) return json(...no(401, "not_signed_in", "agent", "sign in to this manager as the agent itself"));
          if (!this.agents.has(who)) return json(...no(404, "unknown_agent", "agent", `${who} is not connected here`));
          return json(200, { grants: this.grantsFor(who) });
        } catch (e) { return json(...no(502, "paymaster_error", "later", String(e?.message || e))); }
      }
      json(404, { error: "no_route" });
    });
    await new Promise((r) => this.server.listen(port, "127.0.0.1", r));
    this.origin = `http://127.0.0.1:${this.server.address().port}`;
    return this.origin;
  }

  close() { return new Promise((r) => (this.server ? this.server.close(r) : r())); }
}
