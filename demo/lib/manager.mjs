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
// It is the one party that asks a paymaster to commit money. The person
// gives it one more grant, at the paymaster (`pay:setup`, and `pay:commit`
// with a cap, the ceiling). That grant is NOT passed on: an agent that wants
// money committed signs in here as itself and asks; the manager applies the
// agent's limits and, if they allow it, asks the paymaster under the person's
// grant and passes the answer back. It is shown the money part of the terms
// and the hash of the rest, never the rest.
//
// What stands in for what:
// - people, agents and limits live in memory (a real manager has accounts and
//   a settings page);
// - `connectPerson`, `connectAgent` and `setUpAccount` are called by the demo
//   directly (a real manager does them from its approval screens, and shows
//   the paymaster's setup page to the person in a frame instead of posting
//   the form itself);
// - a scorecard is read from the indexer and its signature is not checked.
//
// HTTP: `POST /api/commit { presentation, agreement, terms: { money, rest_hash } }`
// → the paymaster's answer, or `403 { error, detail }` with `unknown_agent`,
// `paused`, `over_agent_limit` or `reputation_below_minimum`.
// `POST /api/grants { presentation }` → `{ grants: [{ audience, grant }] }`:
// the calling agent's managed grants, each with a fresh agent record (a
// record lasts a day). Both take the agent signed in as itself. `GET /healthz`.
import { createServer } from "node:http";
import { DeviceAgent, AgentManager, MANAGE_AGENTS } from "@browserid-ng/agent";
import { presentationRecords, agreementId, isAgreementId, writerPath, termsParts, totalOf } from "@browserid-ng/agreements";

const minor = (s) => { const [a, b = ""] = String(s).split("."); return Number(a) * 100 + Number(b.padEnd(2, "0")); };
const trim = (u) => String(u).replace(/\/+$/, "");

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
   * `{ max_per_deal?: "25.00", min_reputation?: { indexer, score }, paused?: true }`.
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

  /** The agent a sign-in to this manager is from (signed in as itself), or null. */
  async #signedIn(presentation) {
    const v = await this.verify(presentation || "", this.origin).catch(() => null);
    return v?.ok ? (v.grantee || v.email) : null;
  }

  /** The presentation of `person`'s grant for the paymaster at `origin`, or null when there is none. */
  async #grant(person, origin) {
    const agent = this.people.get(person)?.get(trim(origin));
    return agent ? agent.assertionFor(trim(origin)) : null;
  }

  /**
   * Set up a person's account at a paymaster. Asks for the one-time setup
   * link (`POST /api/accounts/setup`, needs `pay:setup`), then does what the
   * person would do on that page: opens it and submits the form with the two
   * choices. Returns `{ setup_url, expires_in, frame_policy }`, the last being
   * the `Content-Security-Policy` the page was served with.
   */
  async setUpAccount(person, paymasterOrigin, { pay = false, payout = false } = {}) {
    const origin = trim(paymasterOrigin);
    const presentation = await this.#grant(person, origin);
    if (!presentation) throw new Error(`${person} has given no grant for ${origin}`);
    const r = await postJson(`${origin}/api/accounts/setup`, { presentation });
    if (!r.ok) throw new Error(`setup for ${person}: ${r.status} ${JSON.stringify(r.body)}`);
    const { setup_url, expires_in } = r.body;
    const page = await fetch(setup_url);
    if (!page.ok) throw new Error(`setup page for ${person}: ${page.status}`);
    const form = new URLSearchParams();
    if (pay) form.set("pay", "on");
    if (payout) form.set("payout", "on");
    const done = await fetch(setup_url, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" }, body: form.toString() });
    if (!done.ok) throw new Error(`setup form for ${person}: ${done.status}`);
    return { setup_url, expires_in, frame_policy: page.headers.get("content-security-policy") };
  }

  /** `POST /api/accounts/status` under the person's grant → `{ can_pay, can_be_paid, ceiling }`. */
  async accountStatus(person, paymasterOrigin) {
    const origin = trim(paymasterOrigin);
    const presentation = await this.#grant(person, origin);
    if (!presentation) throw new Error(`${person} has given no grant for ${origin}`);
    const r = await postJson(`${origin}/api/accounts/status`, { presentation });
    if (!r.ok) throw new Error(`status for ${person}: ${r.status} ${JSON.stringify(r.body)}`);
    return r.body;
  }

  // ---- committing: what an agent asks for ------------------------------------------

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

  /** Returns `[status, body]`. */
  async commit({ presentation, agreement, terms } = {}) {
    const refuse = (error, detail) => [403, { error, detail }];
    // The agent signed in as itself: the acting identity is what counts.
    const who = await this.#signedIn(presentation);
    const known = who ? this.agents.get(who) : null;
    if (!known) return refuse("unknown_agent", who ? `${who} is not connected here` : "the sign-in did not verify for this manager");
    const { person, limits } = known;
    if (limits.paused) return refuse("paused", `${who} is paused`);

    // The agreement is read from the record. Whether it is a deal at all is
    // the paymaster's to check; here it gives the other party and the paymaster.
    const p = await this.#proposal(agreement).catch(() => null);
    const money = p?.mode === "public" ? termsParts(p.terms).money : terms?.money;
    if (limits.max_per_deal != null) {
      let total = null;
      try { total = totalOf(money); } catch {}
      if (total == null || total > minor(limits.max_per_deal)) {
        return refuse("over_agent_limit", `${who} may commit at most ${limits.max_per_deal} per deal`);
      }
    }
    if (limits.min_reputation) {
      const { indexer, score: min } = limits.min_reputation;
      const other = p ? [p.parties.proposer, p.parties.acceptor].find((x) => x !== who) : null;
      const card = other
        ? await fetch(`${trim(indexer)}/v1/reputation?subject=${encodeURIComponent(other)}`).then((r) => (r.ok ? r.json() : null)).catch(() => null)
        : null;
      const score = Number(card?.score);
      if (!(score >= min)) {
        return refuse("reputation_below_minimum", card ? `${other} is rated ${card.score} at ${indexer}; ${who} needs ${min}` : `no scorecard for the other party at ${indexer}`);
      }
    }
    if (!p) return [409, { error: "no_contract", detail: "no such proposal on the record" }];
    let pay;
    try { pay = await this.paymaster(p.paymaster); } catch (e) { return [409, { error: "wrong_paymaster", detail: e.message }]; }
    const grant = await this.#grant(person, pay.origin);
    if (!grant) return refuse("no_grant", `${person} has given no grant for ${pay.origin}`);
    const r = await postJson(`${pay.origin}/api/commit`, { presentation: grant, agreement, terms });
    return [r.status, r.body];
  }

  async listen(port = 0) {
    this.server = createServer(async (req, res) => {
      const json = (code, obj) => { res.writeHead(code, { "content-type": "application/json" }); res.end(JSON.stringify(obj)); };
      const u = new URL(req.url, "http://x");
      if (req.method === "GET" && u.pathname === "/healthz") return json(200, { ok: true });
      if (req.method === "POST" && (u.pathname === "/api/commit" || u.pathname === "/api/grants")) {
        const chunks = [];
        for await (const c of req) chunks.push(c);
        let body;
        try { body = JSON.parse(Buffer.concat(chunks).toString()); } catch { return json(400, { error: "bad_request", detail: "body is not JSON" }); }
        try {
          if (u.pathname === "/api/commit") return json(...(await this.commit(body)));
          const who = await this.#signedIn(body.presentation);
          if (!who || !this.agents.has(who)) return json(403, { error: "unknown_agent", detail: who ? `${who} is not connected here` : "the sign-in did not verify for this manager" });
          return json(200, { grants: this.grantsFor(who) });
        } catch (e) { return json(502, { error: "manager_failed", detail: String(e?.message || e) }); }
      }
      json(404, { error: "no_route" });
    });
    await new Promise((r) => this.server.listen(port, "127.0.0.1", r));
    this.origin = `http://127.0.0.1:${this.server.address().port}`;
    return this.origin;
  }

  close() { return new Promise((r) => (this.server ? this.server.close(r) : r())); }
}
