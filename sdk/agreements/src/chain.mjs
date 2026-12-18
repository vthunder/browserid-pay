// Record access through an sbo-daemon: reads (`/v1/object`, `/v1/list`), the
// record's clock (`/v1/head`) and writes (`POST /v1/submit`), always with
// `repo=`. Every object comes back with `block` (its place in the record's
// order: sort by it, never do arithmetic on it), `time` (UNIX seconds, the
// time the record included it; null until it is confirmed, except as below)
// and `landed` (false for a pending entry counted provisionally), and `grantor`
// (whose grant the entry was written under, when that is not the writer
// itself; null otherwise). The daemon holds the repo's
// TurboDA credentials and refreshes issuer DNSSEC evidence ahead of any write
// that needs it, so agents carry no chain keys of their own.
import { parseEnvelope } from "./envelope.mjs";

// Preconfirmations (sbo-9dxd). A daemon that preconfirms keeps every write it
// accepted until the write is final, and promises to land it. Reading from
// such a daemon, a pending entry counts provisionally: it is given the
// record's current time (it can only land at or after it) and `landed:
// false`. That is safe to act on for the agent's next step because one
// node lands its writes in the order it accepted them: anything written
// through it after reading a pending entry lands after that entry. What is
// final still needs `landed !== false` (the paymaster and the adjudicator act
// only on confirmed entries in any case). A daemon that does not preconfirm
// drops pending writes it could not land, so its pending entries are not
// counted at all.

export const DEFAULTS = {
  daemon: "https://da.sandmill.org",
  repo: "sbo+raw://avail:turing:506/",
};

export class DaemonChain {
  /**
   * `provisional`: count pending entries provisionally (see above). `"auto"`
   * (the default) does when the daemon preconfirms writes.
   */
  constructor({ daemon = DEFAULTS.daemon, repo = DEFAULTS.repo, http = fetch, provisional = "auto" } = {}) {
    this.daemon = daemon.replace(/\/+$/, "");
    this.repo = repo;
    this.http = http;
    this.provisional = provisional;
    this.#nowCache = null;
  }

  #nowCache;

  /** Whether this daemon preconfirms: it answers `/v1/submission`. Asked once. */
  async preconfirms() {
    if (this.provisional !== "auto") return !!this.provisional;
    if (this.#preconfirms === undefined) {
      this.#preconfirms = (async () => {
        try {
          // A malformed hash: 400 from a daemon that has the route, 404 from one that does not.
          const r = await this.http(`${this.daemon}/v1/submission?${this.#q({ hash: "-" })}`);
          return r.status === 400;
        } catch { return undefined; }
      })();
    }
    const yes = await this.#preconfirms;
    if (yes === undefined) this.#preconfirms = undefined;
    return !!yes;
  }

  #preconfirms;

  /** Give pending entries the record's current time, when this daemon preconfirms. */
  async #provisional(views) {
    if (!views.some((v) => v && v.landed === false) || !(await this.preconfirms())) return views;
    // The clock is read at most every two seconds for this.
    if (!this.#nowCache || Date.now() - this.#nowCache.at > 2000) {
      this.#nowCache = { at: Date.now(), now: this.now().catch(() => null) };
    }
    const now = await this.#nowCache.now;
    if (!Number.isFinite(now)) return views;
    return views.map((v) => (v && v.landed === false ? { ...v, time: now } : v));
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
    return (await this.#provisional([normalizeView(await r.json())]))[0];
  }

  /** Confirmed objects under `prefix` (each normalized like `get`). */
  async list(prefix) {
    const r = await this.http(`${this.daemon}/v1/list?${this.#q({ prefix })}`);
    if (!r.ok) throw new Error(`daemon /v1/list ${r.status}`);
    const j = await r.json();
    const items = Array.isArray(j) ? j : j.objects || j.items || [];
    return this.#provisional(items.map(normalizeView));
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
  // Whose grant the entry was written under, when the writer acted for someone else.
  const grantor = typeof v.grantor === "string" && v.grantor && v.grantor !== author ? v.grantor : null;
  // `position`: the entry's place among the writes in its block. With
  // `block` it is the record's order; absent while pending.
  const position = v.confirmed !== false && Number.isInteger(v.position) ? v.position : null;
  // A pending entry has no place in the record's order yet: the daemon
  // serves its head at submission as `block`, which can be older than an
  // entry submitted earlier that landed since.
  const block = v.confirmed !== false ? (v.block ?? v.confirmed_block ?? null) : null;
  return { path, id, payload, author, grantor, block, position, time, landed: v.confirmed !== false, raw: v };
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
    // The writer is the innermost record's grantee (with a chain, the agent:
    // never the manager), and the write was made under the root grant's
    // grantor, when that is not the writer. Read off the presentation
    // without checking it: this record is a test double.
    const pres = headers["Auth-Cert"] ? presentationRecords(headers["Auth-Cert"]) : null;
    // As the daemon does (sbo Q6): a write names its Owner or Creator, with
    // no fallback to the signing key, and the presentation must speak for it.
    const named = headers.Owner || headers.Creator;
    if (!named) throw new Error("daemon /v1/submit 400: Attribution: no owner: a write must name an Owner or Creator that is a name or an email (no signer-key fallback)");
    const writer = pres ? (pres.record.grantee || pres.record.agent || null) : null;
    if (writer && named !== writer) throw new Error(`daemon /v1/submit 400: Attribution: ${named} is not who the presentation speaks for (${writer})`);
    const author = named;
    const grantor = pres?.root.grantor && pres.root.grantor !== author ? pres.root.grantor : null;
    if (!agreementWriteAllowed(headers.Path, author)) throw new Error(`policy: ${author} may not write ${headers.Path}`);
    if (this.objects.some((o) => this.#key(o.path, o.id) === k)) return `dup-${this.submissions}`; // slot taken: disregarded
    let parsed = payload.toString("utf8");
    try { parsed = JSON.parse(parsed); } catch {}
    this.objects.push({ path: headers.Path, id: headers.ID, payload: parsed, author, grantor, ...this.#stamp(), headers, raw: null });
    return `sub-${this.submissions}`;
  }
  /**
   * Put an object directly (fixtures, and the test doubles for the services).
   * The agreements rule still applies, and so does first-write-wins: a second
   * write to a taken slot is disregarded and returns false.
   */
  put(path, id, payload, author = "sys", { schema = null, related = [], grantor = null } = {}) {
    if (!agreementWriteAllowed(path, author)) throw new Error(`policy: ${author} may not write ${path}`);
    if (this.objects.some((o) => o.path === path && o.id === id)) return false;
    this.objects.push({
      path, id, payload, author, grantor: grantor && grantor !== author ? grantor : null, ...this.#stamp(),
      headers: schema ? { "Content-Schema": schema } : {},
      raw: schema || related.length ? { content_schema: schema, related, confirmed: true } : null,
    });
    return true;
  }
}

const TYP_AGENT_RECORD = "browserid-agent-record-v1";
const isWarrantTyp = (t) => t === "browserid-warrant-v2" || t === "browserid-warrant-v1";

/** The claims of one compact JWS, or null. */
function claimsOf(jws) {
  try {
    const c = JSON.parse(Buffer.from(String(jws).split(".")[1], "base64url").toString("utf8"));
    return c && typeof c === "object" ? c : null;
  } catch { return null; }
}

/**
 * The records in a tilde-joined bundle, found by each object's `typ`, never
 * by its position. It reads a presentation of four objects
 * (`access_cert ~ assertion ~ warrant ~ config_cert`), a managed agent's seven
 * (`access_cert ~ assertion ~ agent_record ~ manager_config_cert ~
 * registration ~ manager_grant ~ owner_config_cert`), and the grants an agent
 * stores (`warrant ~ config_cert`, or the five objects a manager hands over).
 *
 * Returns `{ record, root, managed }`, or null when there is no warrant:
 * - `record`: the claims of the INNERMOST record, the one that binds the
 *   caller. Its `grantee` is who acts, and its `scopes` and `audience` are
 *   what they may do and where. The agent record when there is one, else the
 *   warrant.
 * - `root`: the claims of the owner's grant. Its `grantor` is the person the
 *   act is for. With no agent record it is the same object as `record`.
 * - `managed`: whether there is an agent record. `record.manager` is then the
 *   manager, which is neither the actor nor the grantor.
 *
 * Nothing is verified here: it is for test doubles and for "what do I already
 * hold?", never for deciding whom to trust.
 */
export function presentationRecords(bundle) {
  let record = null, root = null;
  for (const part of String(bundle ?? "").split("~")) {
    const c = claimsOf(part);
    if (c?.typ === TYP_AGENT_RECORD) record ??= c; // the first is the innermost
    else if (isWarrantTyp(c?.typ)) root = c;
  }
  return root ? { record: record || root, root, managed: !!record } : null;
}
