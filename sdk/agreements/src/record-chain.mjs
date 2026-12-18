// The Dulybound record as this SDK's record layer.
//
// The SDK was written against a record of objects at paths
// (`/agreements/<id>/<writer>/…`). The record keeps a deal as a list of signed
// entries instead, checks each against the deal's rules when it is written,
// and refuses what does not fit. This class shows a deal's entries to the SDK
// in the shape it reads (`get`, `list`, `now`) and turns the SDK's writes into
// entries (`write`).
//
// What is read is checked against the log when a `trust` is given: every
// entry has a receipt signed by the log and its countersigners, for a line
// made with the deal's key.
import { randomBytes } from "node:crypto";
import { Record, RecordError } from "./record.mjs";

const EVIDENCE = new Set(["delivery", "acknowledgement", "changes", "dispute", "response", "replace_adjudicator", "handoff", "receipt"]);
const AGREEMENT = /^\/agreements\/(agr_[A-Za-z0-9_-]{43})\/(?:([^/]+)\/(evidence\/)?)?$/;

export class RecordChain {
  /**
   * @param {object} o
   * @param {string} o.url     the record's address (also the audience grants name)
   * @param {object} [o.trust] a `Trust` from record.mjs; without it nothing read is checked
   * @param {string} [o.gate]  a gate's address, for stamping a dispute the record will not take
   * @param {number} [o.freshMs] how long a deal just read is reused (default 300)
   */
  constructor({ url, trust = null, gate = null, http = fetch, freshMs = 300 } = {}) {
    this.url = String(url).replace(/\/+$/, "");
    this.repo = new URL(this.url).origin;
    this.trust = trust;
    this.gate = gate;
    this.http = http;
    this.freshMs = freshMs;
    this.#deals = new Map();
  }

  #deals;
  #record = null;
  // Makes sure the agent holds a grant for the record, asking its person if not.
  #ensure = null;

  /** The scopes a grant for the record carries. */
  scopes() { return ["record:write"]; }

  /** Whose reads and writes these are. Called once by `Agreements`. */
  attach(agent, { ensure = null } = {}) {
    this.#ensure = ensure;
    this.#record = new Record({ url: this.url, agent, trust: this.trust, gate: this.gate, http: this.http });
    return this;
  }

  get record() {
    if (!this.#record) throw new Error("RecordChain: no agent attached");
    return this.#record;
  }

  /** The record's clock, in UNIX seconds. */
  async now() {
    const r = await this.http(`${this.url}/v1/time`);
    if (!r.ok) throw new Error(`record /v1/time ${r.status}`);
    const t = (await r.json())?.time_ms;
    if (!Number.isFinite(t)) throw new Error("record /v1/time: no time");
    return Math.floor(t / 1000);
  }

  /** A deal's entries, as the objects the SDK reads. Null when the record
   *  has no such deal for this agent. */
  async #deal(id, { fresh = false } = {}) {
    const had = this.#deals.get(id);
    if (had && !fresh && Date.now() - had.at < this.freshMs) return had;
    await this.#ensure?.();
    let view;
    try {
      // Entries never change: only those past the last one seen are asked for.
      view = had ? await this.record.deal(id, { after: had.entries.length - 1 }) : await this.record.deal(id);
    } catch (e) {
      if (e instanceof RecordError && e.code === "no_deal") return null;
      throw e;
    }
    const entries = had ? [...had.entries] : [];
    const checked = view.checked || (view.entries || []).map((e) => ({ n: e.n, index: e.index, timeMs: e.time_ms, entry: JSON.parse(Buffer.from(e.signed.entry, "base64url").toString("utf8")) }));
    for (const [i, c] of checked.entries()) entries.push({ ...c, person: view.entries[i].person });
    const deal = { at: Date.now(), id, key: Buffer.from(view.key, "base64url"), status: view.status, state: view.deal, entries, objects: entries.map((e) => objectOf(id, e, entries)) };
    this.#deals.set(id, deal);
    return deal;
  }

  /** The deal as the record has it: `{ status, state, entries }`. */
  async deal(id, opts) { return this.#deal(id, opts); }

  async get(path, id) {
    const m = AGREEMENT.exec(path);
    if (!m) return null; // listings, /sys/: not on the record
    const deal = await this.#deal(m[1]);
    return deal?.objects.find((o) => o.path === path && o.id === id) ?? null;
  }

  async list(prefix) {
    if (prefix === "/agreements/") {
      await this.#ensure?.();
      const mine = await this.record.deals();
      const deals = await Promise.all(mine.slice(0, 200).map((d) => this.#deal(d.id).catch(() => null)));
      return deals.filter(Boolean).flatMap((d) => d.objects.filter((o) => o.id === "proposal"));
    }
    const m = /^\/agreements\/(agr_[A-Za-z0-9_-]{43})\//.exec(prefix);
    if (!m) return [];
    const deal = await this.#deal(m[1]);
    return deal ? deal.objects.filter((o) => o.path.startsWith(prefix)) : [];
  }

  /**
   * One write, as the SDK makes it: `{ path, id, payload }` becomes an entry.
   * The record answers once the entry has its place, or refuses it; the
   * refusal's rule is the error's code.
   */
  async write({ path, id, payload }) {
    const m = AGREEMENT.exec(path);
    if (!m || !m[2]) throw new RecordError("unsupported", `the record keeps deals only, not ${path}`);
    const proposal = id === "proposal" && !m[3];
    const kind = proposal ? "proposal" : m[3] ? payload?.kind : id;
    if (m[3] ? !EVIDENCE.has(kind) : EVIDENCE.has(kind)) throw new RecordError("unsupported", `not an entry the record knows: ${kind}`);
    let body = payload;
    if (m[3]) {
      body = { ...payload, ev: id };
      if (kind === "receipt") {
        // A receipt names its handoff by the handoff's number in the deal.
        const deal = await this.#deal(m[1], { fresh: true });
        const handoff = deal?.objects.find((o) => o.id === payload.handoff);
        if (!handoff) throw new RecordError("bad_entry", "the receipt names no handoff of this deal");
        body.handoff = handoff.n;
        body.handoff_ev = payload.handoff;
      }
    }
    const entry = proposal ? { kind, body } : { kind, deal: m[1], body };
    const placed = await this.record.write(entry, proposal ? { key: randomBytes(32) } : {});
    this.#deals.delete(placed.deal);
    return { submission: `${placed.deal}:${placed.n}`, placed };
  }

  /** Not how this record is written: entries go through `write`. */
  async submit() { throw new RecordError("unsupported", "the record takes entries, not signed objects"); }
}

/** One entry, as the object the SDK reads at its writer's place. */
function objectOf(deal, e, entries) {
  const { kind, by, body = {} } = e.entry;
  const evidence = EVIDENCE.has(kind);
  let payload = kind === "proposal" ? body : { ...body, id: deal };
  let id = kind;
  if (evidence) {
    id = typeof body.ev === "string" ? body.ev : `ev_${e.n}`;
    payload = { v: 1, ...body, id: deal, kind, by };
    delete payload.ev;
    if (kind === "receipt" && Number.isInteger(body.handoff)) {
      const handoff = entries.find((x) => x.n === body.handoff);
      payload.handoff = body.handoff_ev ?? handoff?.entry?.body?.ev ?? `ev_${body.handoff}`;
      delete payload.handoff_ev;
    }
  } else if (kind === "acceptance") {
    payload = { v: 1, ...payload };
  }
  return {
    path: `/agreements/${deal}/${by}/${evidence ? "evidence/" : ""}`,
    id, payload, author: by,
    grantor: e.person && e.person !== by ? e.person : null,
    // The entry's place in the log is its place in the record's order.
    block: e.index, position: 0,
    time: Math.floor(e.timeMs / 1000), timeMs: e.timeMs,
    landed: true, n: e.n, raw: e,
  };
}
