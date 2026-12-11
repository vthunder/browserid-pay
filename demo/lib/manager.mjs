// The reference manager. A STAND-IN for the real manager, which is not built
// yet: it exists so the whole flow can run in this repo, and it is not meant
// to be deployed.
//
// A manager is the one party that asks a paymaster to commit money. A person
// gives it one grant at the paymaster (`pay:setup`, and `pay:commit` with a
// cap, the ceiling); it connects that person's agents and keeps a limit for
// each. An agent that wants money committed signs in here as itself and asks;
// the manager applies the agent's limits and, if they allow it, asks the
// paymaster under the person's grant and passes the answer back. It is shown
// the money part of the terms and the hash of the rest, never the rest.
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
// `paused`, `over_agent_limit` or `reputation_below_minimum`. `GET /healthz`.
import { createServer } from "node:http";
import { DeviceAgent } from "@browserid-ng/agent";
import { agreementId, isAgreementId, writerPath, termsParts, totalOf } from "@browserid-ng/agreements";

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
    const r = await postJson(`${idp}/demo/credential`, { identity });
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
    this.people = new Map(); // person -> Map(paymaster origin -> DeviceAgent holding that person's grant)
    this.agents = new Map(); // agent identity -> { person, limits }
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
   * Connect one of a person's agents, with its limits:
   * `{ max_per_deal?: "25.00", min_reputation?: { indexer, score }, paused?: true }`.
   * Calling it again replaces the limits.
   */
  connectAgent(agent, person, limits = {}) {
    this.agents.set(agent, { person, limits });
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
    const v = await this.verify(presentation || "", this.origin).catch(() => null);
    const who = v?.ok ? (v.grantee || v.email) : null;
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
      if (req.method === "POST" && u.pathname === "/api/commit") {
        const chunks = [];
        for await (const c of req) chunks.push(c);
        let body;
        try { body = JSON.parse(Buffer.concat(chunks).toString()); } catch { return json(400, { error: "bad_request", detail: "body is not JSON" }); }
        try { return json(...(await this.commit(body))); } catch (e) { return json(502, { error: "manager_failed", detail: String(e?.message || e) }); }
      }
      json(404, { error: "no_route" });
    });
    await new Promise((r) => this.server.listen(port, "127.0.0.1", r));
    this.origin = `http://127.0.0.1:${this.server.address().port}`;
    return this.origin;
  }

  close() { return new Promise((r) => (this.server ? this.server.close(r) : r())); }
}
