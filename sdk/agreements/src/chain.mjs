// Record access through an sbo-daemon: reads (`/v1/object`, `/v1/list`), the
// record's clock (`/v1/head`) and writes (`POST /v1/submit`), always with
// `repo=`. Every object comes back with `block` (its place in the record's
// order: sort by it, never do arithmetic on it) and `time` (UNIX seconds, the
// time the record included it; null until it is confirmed). The daemon holds the repo's
// TurboDA credentials and refreshes issuer DNSSEC evidence ahead of any write
// that needs it, so agents carry no chain keys of their own.
import { parseEnvelope } from "./envelope.mjs";

export const DEFAULTS = {
  daemon: "https://da.sandmill.org",
  repo: "sbo+raw://avail:turing:506/",
};

export class DaemonChain {
  constructor({ daemon = DEFAULTS.daemon, repo = DEFAULTS.repo, http = fetch } = {}) {
    this.daemon = daemon.replace(/\/+$/, "");
    this.repo = repo;
    this.http = http;
  }

  #q(params) {
    const u = new URLSearchParams({ ...params, repo: this.repo });
    return u.toString();
  }

  /** One confirmed object → { payload (parsed JSON when JSON), headers?, raw } or null. */
  async get(path, id) {
    const r = await this.http(`${this.daemon}/v1/object?${this.#q({ path, id })}`);
    if (r.status === 404) return null;
    if (!r.ok) throw new Error(`daemon /v1/object ${r.status}`);
    return normalizeView(await r.json());
  }

  /** Confirmed objects under `prefix` (each normalized like `get`). */
  async list(prefix) {
    const r = await this.http(`${this.daemon}/v1/list?${this.#q({ prefix })}`);
    if (!r.ok) throw new Error(`daemon /v1/list ${r.status}`);
    const j = await r.json();
    const items = Array.isArray(j) ? j : j.objects || j.items || [];
    return items.map(normalizeView);
  }

  /**
   * The record's current time, in UNIX seconds. This is "now" for every
   * deadline: a deadline has passed once this is past it. Never the local
   * clock.
   *
   * Deliberately throws rather than returning a fallback: a caller that cannot
   * read the record's time must fail closed, not invent one
   * (browserid-pay-e1ou).
   */
  async now() {
    const r = await this.http(`${this.daemon}/v1/head?${this.#q({})}`);
    if (!r.ok) throw new Error(`daemon /v1/head ${r.status}`);
    const j = await r.json();
    const t = j?.time;
    if (!Number.isFinite(t)) throw new Error("daemon /v1/head: no time");
    return t;
  }

  /** Submit signed wire bytes through the daemon. Returns the submission id. */
  async submit(wire) {
    const r = await this.http(`${this.daemon}/v1/submit?${this.#q({})}`, {
      method: "POST",
      headers: { "content-type": "application/octet-stream" },
      body: wire,
    });
    if (!r.ok) throw new Error(`daemon /v1/submit ${r.status}: ${await r.text().catch(() => "")}`);
    const j = await r.json();
    if (j.evidence_refreshed?.length) this.lastEvidenceRefreshed = j.evidence_refreshed;
    return j.submission_id || j.hash || "submitted";
  }
}

// The daemon's object view carries the payload in one of a few shapes across
// versions; take the first that looks like content, and parse JSON when it is.
export function normalizeView(v) {
  if (!v || typeof v !== "object") return null;
  // sbo-daemon (2026-09): `value` is the parsed JSON, `payload_text` the raw
  // text; older/other shapes below.
  let payload = v.value ?? v.payload ?? v.payload_text ?? v.content ?? v.object?.payload ?? v.object?.content ?? null;
  if (typeof payload === "string") {
    if (v.encoding === "base64" || v.payload_encoding === "base64") payload = Buffer.from(payload, "base64").toString("utf8");
    try { payload = JSON.parse(payload); } catch {}
  }
  const path = v.path ?? v.object?.path ?? null;
  const id = v.id ?? v.object?.id ?? null;
  const author = v.attributed_email ?? v.owner_ref ?? v.owner ?? v.creator ?? v.object?.owner ?? null;
  // A time is honoured only on a confirmed entry: a pending one has not been
  // included, so it has no time and has met no deadline.
  const time = v.confirmed === true && Number.isFinite(v.time) ? v.time : null;
  return { path, id, payload, author, block: v.block ?? v.confirmed_block ?? null, time, raw: v };
}

/**
 * The record's rule for agreements: each writer has its own place,
 * `/agreements/<id>/<writer>/…`, and only that writer may create there.
 * Nothing may be written straight under `/agreements/<id>/`. Paths outside
 * `/agreements/` are not this rule's business. The in-memory record and the
 * demo's stub daemon both apply it, so tests meet the same refusal the real
 * record gives.
 */
export function agreementWriteAllowed(path, author) {
  if (!String(path).startsWith("/agreements/")) return true;
  const m = /^\/agreements\/[^/]+\/([^/]+)\//.exec(path);
  return !!m && m[1] === author;
}

/**
 * In-memory record for tests: ordered, first-write-wins per (path,id), and a
 * write under `/agreements/` is refused unless its author owns that place. It
 * keeps its own clock (seconds): each write is given the current time and
 * moves the clock on one second, and `advance(seconds)` moves it further.
 */
export class MemoryChain {
  constructor({ start = 1 } = {}) { this.objects = []; this.submissions = 0; this.clock = start; }
  #key(path, id) { return `${path}${id}`; }
  async get(path, id) {
    const k = this.#key(path, id);
    return this.objects.find((o) => this.#key(o.path, o.id) === k) || null;
  }
  async list(prefix) { return this.objects.filter((o) => o.path.startsWith(prefix)); }
  /** The record's current time: never behind the newest object's time. */
  async now() { return this.clock; }
  /**
   * Let `seconds` pass on the record's clock without a write. Sleeping does
   * nothing here: deadlines are read against this clock, not the machine's,
   * which keeps the tests instant and deterministic.
   */
  advance(seconds = 1) { this.clock += seconds; return this; }
  #stamp() { return { block: this.objects.length + 1, time: this.clock++ }; }
  async submit(wire) {
    const { headers, payload } = parseEnvelope(wire);
    const k = this.#key(headers.Path, headers.ID);
    this.submissions++;
    const author = headers.Owner || (headers["Auth-Cert"] ? authorFromPresentation(headers["Auth-Cert"]) : headers["Public-Key"]);
    if (!agreementWriteAllowed(headers.Path, author)) throw new Error(`policy: ${author} may not write ${headers.Path}`);
    if (this.objects.some((o) => this.#key(o.path, o.id) === k)) return `dup-${this.submissions}`; // slot taken: disregarded
    let parsed = payload.toString("utf8");
    try { parsed = JSON.parse(parsed); } catch {}
    this.objects.push({ path: headers.Path, id: headers.ID, payload: parsed, author, ...this.#stamp(), headers, raw: null });
    return `sub-${this.submissions}`;
  }
  /** Put an object directly (fixtures). The agreements rule still applies. */
  put(path, id, payload, author = "sys", { schema = null, related = [] } = {}) {
    if (!agreementWriteAllowed(path, author)) throw new Error(`policy: ${author} may not write ${path}`);
    this.objects.push({
      path, id, payload, author, ...this.#stamp(),
      headers: schema ? { "Content-Schema": schema } : {},
      raw: schema || related.length ? { content_schema: schema, related, confirmed: true } : null,
    });
  }
}

function authorFromPresentation(p) {
  try {
    const warrant = p.split("~")[2];
    const claims = JSON.parse(Buffer.from(warrant.split(".")[1], "base64url").toString("utf8"));
    return claims.grantee || claims.agent || null;
  } catch { return null; }
}
