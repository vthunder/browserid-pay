// A copy of dulybound-record's js/src/record.mjs (@dulybound/record), kept
// here until that package is published. Change it there, then copy.
// The Dulybound record, from JavaScript: check a receipt, check that a deal
// read from the store is the deal the log holds, sign and write entries.
// No dependencies; ML-DSA-44 is Node's (24.7 and later).
//
// Formats are those of docs/design.md and docs/entries.md, and of
// crates/record-core, which this mirrors.
import { createHash, createHmac, createPublicKey, verify as nodeVerify } from "node:crypto";

const LINE_LEN = 73;
const SIG_LEN = 2420; // an ML-DSA-44 signature
const ML_DSA_44 = 0x06; // the signed-note signature type
const sha256 = (...parts) => {
  const h = createHash("sha256");
  for (const p of parts) h.update(p);
  return h.digest();
};
const b64u = (b) => Buffer.from(b).toString("base64url");

export class RecordError extends Error {
  constructor(code, detail) {
    super(detail ? `${code}: ${detail}` : code);
    this.code = code;
    this.detail = detail;
  }
}
const fail = (code, detail) => { throw new RecordError(code, detail); };

// --- lines, tags ----------------------------------------------------------

/** A log line: `kind(1) | time_ms(8, big-endian) | tag(32) | hash(32)`. */
export function parseLine(bytes) {
  const b = Buffer.from(bytes);
  if (b.length !== LINE_LEN) fail("malformed", "a line is 73 bytes");
  const kind = b[0] === 1 ? "entry" : b[0] === 2 ? "stamped" : fail("malformed", "unknown kind of line");
  return { kind, timeMs: Number(b.readBigUInt64BE(1)), tag: b.subarray(9, 41), hash: b.subarray(41, 73), bytes: b };
}

function mac(key, label, parts) {
  const m = createHmac("sha256", key);
  m.update(label);
  m.update(Buffer.from([0]));
  for (const p of parts) m.update(p);
  return m.digest();
}
const u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(n)); return b; };

/** The 32 bytes of a deal id (`agr_` and base64url). */
export function dealDigest(id) {
  const b = String(id).startsWith("agr_") ? Buffer.from(id.slice(4), "base64url") : Buffer.alloc(0);
  if (b.length !== 32) fail("malformed", "not a deal's id");
  return b;
}
/** The tag of a deal's `n`th entry. `key` is the deal's key, 32 bytes. */
export const entryTag = (key, dealId, n) => mac(key, "dulybound-record/v1/entry", [dealDigest(dealId), u64(n)]);
/** The tag of a deal's `n`th stamped dispute. */
export const stampTag = (key, dealId, n) => mac(key, "dulybound-record/v1/stamp", [dealDigest(dealId), u64(n)]);
/** What a line holds of a signed entry. */
export const commitment = (key, signedBytes) => mac(key, "dulybound-record/v1/commit", [signedBytes]);
/** What a stamped line holds of the dispute entry it keeps a place for. */
export const stampCommitment = (key, entryBytes) => mac(key, "dulybound-record/v1/stamp-commit", [entryBytes]);

// --- canonical JSON ---------------------------------------------------------

/** Canonical JSON (RFC 8785) for what entries hold: sorted keys, no
 *  whitespace, whole numbers as integers. */
export function canonical(v) {
  if (v === null || typeof v === "boolean") return JSON.stringify(v);
  if (typeof v === "number") {
    if (!Number.isFinite(v)) fail("malformed", "not a JSON number");
    return Number.isInteger(v) ? String(v) : JSON.stringify(v);
  }
  if (typeof v === "string") return JSON.stringify(v);
  if (Array.isArray(v)) return `[${v.map(canonical).join(",")}]`;
  if (typeof v === "object") {
    return `{${Object.keys(v).filter((k) => v[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${canonical(v[k])}`).join(",")}}`;
  }
  return fail("malformed", "not JSON");
}

/** An entry's bytes: what is signed, and for a proposal what the deal's id
 *  is the hash of. */
export function entryBytes(entry) {
  const e = { v: 1, kind: entry.kind, by: entry.by, body: entry.body ?? {} };
  if (entry.deal != null) e.deal = entry.deal;
  return Buffer.from(canonical(e), "utf8");
}
/** A deal's id: the hash of its proposal's body in canonical JSON. */
export const dealId = (proposal) => `agr_${b64u(sha256(Buffer.from(canonical(proposal.body ?? {}), "utf8")))}`;
/** The hash of content as entries carry it. */
export const contentHash = (bytes) => `sha256:${sha256(Buffer.from(bytes)).toString("hex")}`;

// --- signed states and receipts --------------------------------------------

function parseVkey(vkey) {
  const text = String(vkey);
  const [a, b] = [text.indexOf("+"), text.indexOf("+", text.indexOf("+") + 1)];
  if (a <= 0 || b < 0) fail("key", "a verifier key is <name>+<id>+<key>");
  const name = text.slice(0, a);
  const id = parseInt(text.slice(a + 1, b), 16);
  const key = Buffer.from(text.slice(b + 1), "base64");
  if (key[0] !== ML_DSA_44 || key.length !== 1313) fail("key", `${name}: not an ML-DSA-44 key`);
  if (sha256(name, "\n", key).readUInt32BE(0) !== id) fail("key", `${name}: the key id does not match the key`);
  return { name, id, pub: createPublicKey({ format: "jwk", key: { kty: "AKP", alg: "ML-DSA-44", pub: b64u(key.subarray(1)) } }) };
}

function lenPrefixed(s) {
  const b = Buffer.from(s, "utf8");
  if (b.length < 1 || b.length > 255) fail("malformed", "a name is 1 to 255 bytes");
  return Buffer.concat([Buffer.from([b.length]), b]);
}

/** Who must have signed a state for it to count: the log and its
 *  countersigners, each by its verifier key. */
export class Trust {
  constructor(logVkey, countersignerVkeys = []) {
    this.log = parseVkey(logVkey);
    this.signers = [this.log, ...countersignerVkeys.map(parseVkey)];
    this.origin = this.log.name;
  }

  /** From the log's `/v1/keys`. Take the keys from somewhere you trust: a
   *  log can say anything about itself. */
  static fromKeys(keys) { return new Trust(keys.log, keys.countersigners || []); }

  /** Checks a signed state (a checkpoint note) → { origin, size, hash,
   *  signedAt: [[name, ms]] }. Every signer must have signed it. */
  openState(checkpoint) {
    const text = String(checkpoint);
    const split = text.indexOf("\n\n");
    if (split < 0) fail("state", "not a signed note");
    const body = text.slice(0, split + 1);
    const [origin, sizeText, hashText] = body.split("\n");
    if (!/^(0|[1-9][0-9]*)$/.test(sizeText || "")) fail("state", "the state has no size");
    const size = Number(sizeText);
    const hash = Buffer.from(hashText || "", "base64");
    if (hash.length !== 32) fail("state", "the state has no root hash");
    if (origin !== this.origin) fail("origin", `the state is ${origin}'s, not ${this.origin}'s`);
    const sigs = text.slice(split + 2).split("\n").filter((l) => l.startsWith("— ")).map((l) => {
      const [, name, blob] = l.split(" ");
      const b = Buffer.from(blob || "", "base64");
      return { name, id: b.length >= 4 ? b.readUInt32BE(0) : -1, sig: b.subarray(4) };
    });
    const signedAt = [];
    for (const s of this.signers) {
      const found = sigs.find((x) => x.name === s.name && x.id === s.id && x.sig.length === 8 + SIG_LEN);
      if (!found) fail("unsigned", `${s.name} has not signed this state`);
      const seconds = found.sig.readBigUInt64BE(0);
      const message = Buffer.concat([Buffer.from("subtree/v1\n\0", "latin1"), lenPrefixed(s.name), u64(seconds), lenPrefixed(origin), u64(0), u64(size), hash]);
      if (!nodeVerify(null, message, s.pub, found.sig.subarray(8))) fail("state", `${s.name}'s signature does not check`);
      signedAt.push([s.name, Number(seconds) * 1000]);
    }
    return { origin, size, hash, signedAt };
  }

  /** Checks a receipt → { index, line, stateSize, signedAt }. */
  verify(receipt) {
    const line = parseLine(Buffer.from(receipt.line, "base64"));
    const state = this.openState(receipt.checkpoint);
    const proof = (receipt.proof || []).map((h) => {
      const b = Buffer.from(h, "base64");
      if (b.length !== 32) fail("malformed", "a proof hash is not 32 bytes");
      return b;
    });
    const root = rootFromInclusion(receipt.index, state.size, sha256(Buffer.from([0]), line.bytes), proof);
    if (!root || !root.equals(state.hash)) fail("proof", "the line is not in the state the receipt names");
    return { index: receipt.index, line, stateSize: state.size, signedAt: state.signedAt };
  }
}

/** RFC 9162, 2.1.3.2: the root an inclusion proof leads to, or null. */
function rootFromInclusion(index, size, leaf, proof) {
  if (!Number.isSafeInteger(index) || index < 0 || index >= size) return null;
  let fn = BigInt(index), sn = BigInt(size) - 1n, r = leaf;
  for (const p of proof) {
    if (sn === 0n) return null;
    if ((fn & 1n) === 1n || fn === sn) {
      r = sha256(Buffer.from([1]), p, r);
      while ((fn & 1n) === 0n && fn !== 0n) { fn >>= 1n; sn >>= 1n; }
    } else {
      r = sha256(Buffer.from([1]), r, p);
    }
    fn >>= 1n; sn >>= 1n;
  }
  return sn === 0n ? r : null;
}

// --- a deal read from the store ---------------------------------------------

/**
 * Checks a deal as the store gave it (`GET /v1/deals/{id}`) against the log:
 * each entry has a receipt that checks, for a line carrying that entry's tag
 * and hash under the deal's key, and the entries are numbered with no gaps
 * from `first`. Returns the entries opened:
 * `[{ n, index, timeMs, kind, by, body, entry, signed }]`.
 *
 * What this cannot show is that the store gave every entry up to now: ask
 * the log (or the gate) for the tag after the last one to know.
 */
export function checkDeal(view, trust, { first = 0 } = {}) {
  const key = Buffer.from(view.key, "base64url");
  if (key.length !== 32) fail("malformed", "the deal's key is not 32 bytes");
  const out = [];
  let n = first, lastTime = 0;
  for (const e of view.entries || []) {
    if (e.n !== n) fail("gap", `entry ${n} is missing`);
    if (!e.receipt) fail("unpublished", `entry ${n} has no receipt yet`);
    const checked = trust.verify(e.receipt);
    const signedBytes = Buffer.from(canonical(e.signed), "utf8");
    if (checked.index !== e.index) fail("mismatch", `entry ${n}: the receipt is for another line`);
    if (checked.line.kind !== "entry" || !checked.line.tag.equals(entryTag(key, view.id, n))) fail("mismatch", `entry ${n}: the line is not this deal's entry ${n}`);
    if (!checked.line.hash.equals(commitment(key, signedBytes))) fail("mismatch", `entry ${n}: the line is for other content`);
    if (checked.line.timeMs < lastTime) fail("mismatch", `entry ${n}: earlier than the entry before it`);
    lastTime = checked.line.timeMs;
    const bytes = Buffer.from(e.signed.entry, "base64url");
    const entry = JSON.parse(bytes.toString("utf8"));
    if (!entryBytes(entry).equals(bytes)) fail("mismatch", `entry ${n}: not in canonical form`);
    if (n === 0 ? dealId(entry) !== view.id : entry.deal !== view.id) fail("mismatch", `entry ${n}: belongs to another deal`);
    out.push({ n, index: e.index, timeMs: checked.line.timeMs, kind: entry.kind, by: entry.by, body: entry.body, entry, signed: e.signed });
    n += 1;
  }
  return out;
}

// --- writing ----------------------------------------------------------------

const CONTEXT = Buffer.from("dulybound-record/v1/entry\n", "utf8");

/**
 * Signs an entry. `presentation` is a BrowserID presentation for the
 * record's address and `accessKey` the access key that made it (an agent's
 * `assertionWithAccessKey(audience)` gives both); `accessKey.signRaw(bytes)`
 * signs.
 */
export function signEntry(entry, { presentation, accessKey }) {
  const bytes = entryBytes(entry);
  return { entry: b64u(bytes), presentation, signature: b64u(accessKey.signRaw(Buffer.concat([CONTEXT, bytes]))) };
}

/** The record over HTTP, for one agent. */
export class Record {
  /**
   * @param {object} o
   * @param {string} o.url       the record's address; also the audience
   * @param {object} o.agent     has `assertionWithAccessKey(audience)` and `email`
   * @param {Trust}  [o.trust]   checks what is read; without it nothing is checked
   * @param {string} [o.gate]    a gate's address, for `stamp`
   */
  constructor({ url, agent, trust = null, gate = null, http = fetch, audience = null }) {
    this.url = String(url).replace(/\/+$/, "");
    this.audience = audience || new URL(this.url).origin;
    this.agent = agent;
    this.trust = trust;
    this.gate = gate && String(gate).replace(/\/+$/, "");
    this.http = http;
  }

  get by() { return this.agent.email; }

  async #json(res) {
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw new RecordError(body.error || `http_${res.status}`, body.detail);
    return body;
  }

  async #auth() {
    const { presentation } = await this.agent.assertionWithAccessKey(this.audience);
    return { authorization: `BrowserID ${presentation}` };
  }

  /**
   * Writes an entry `{ kind, deal?, body? }` by this agent. With a proposal,
   * `key` is the deal's key (32 bytes). Returns `{ deal, n, index, time_ms,
   * receipt, status }`, or throws a RecordError whose `code` is the rule the
   * log refused it under.
   */
  async write(entry, { key = null } = {}) {
    const signed = signEntry({ ...entry, by: this.by }, await this.agent.assertionWithAccessKey(this.audience));
    const body = key ? { ...signed, key: b64u(key) } : signed;
    const placed = await this.#json(await this.http(`${this.url}/v1/entries`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }));
    if (this.trust && placed.receipt) this.trust.verify(placed.receipt);
    return placed;
  }

  /** A deal: `{ id, key, status, deal, entries }`, its entries checked
   *  against the log when there is a `trust`. `after` and `wait` (seconds)
   *  hold the read until there is an entry past number `after`. */
  async deal(id, { after = null, wait = 0 } = {}) {
    const q = after == null ? "" : `?after=${after}&wait=${wait}`;
    const view = await this.#json(await this.http(`${this.url}/v1/deals/${encodeURIComponent(id)}${q}`, { headers: await this.#auth() }));
    if (this.trust) view.checked = checkDeal(view, this.trust, { first: after == null ? 0 : after + 1 });
    return view;
  }

  /** This agent's deals, and those naming it paymaster or adjudicator. */
  async deals() {
    return (await this.#json(await this.http(`${this.url}/v1/deals`, { headers: await this.#auth() }))).deals;
  }

  /** Keeps content for a deal; returns its hash, as an entry names it. */
  async put(deal, bytes) {
    const body = Buffer.from(bytes);
    const hash = contentHash(body);
    await this.#json(await this.http(`${this.url}/v1/deals/${encodeURIComponent(deal)}/content/${hash}`, { method: "PUT", headers: { ...(await this.#auth()), "content-type": "application/octet-stream" }, body }));
    return hash;
  }

  /** Content by its hash, checked against it. */
  async get(deal, hash) {
    const res = await this.http(`${this.url}/v1/deals/${encodeURIComponent(deal)}/content/${hash}`, { headers: await this.#auth() });
    if (!res.ok) await this.#json(res);
    const bytes = Buffer.from(await res.arrayBuffer());
    if (contentHash(bytes) !== hash) fail("mismatch", "the store sent other content");
    return bytes;
  }

  /**
   * For a dispute the log will not take: has the gate stamp a line that
   * holds the dispute's place in the deal. `n` is how many stamped disputes
   * the deal already has. Returns the gate's `{ time_ms, line }`. Write the
   * same dispute entry to the log within 48 hours.
   */
  async stamp(deal, key, disputeEntry, n = 0) {
    if (!this.gate) fail("no_gate", "no gate was given");
    const body = { tag: stampTag(key, deal, n).toString("hex"), hash: stampCommitment(key, entryBytes({ ...disputeEntry, by: this.by })).toString("hex") };
    return this.#json(await this.http(`${this.gate}/v1/stamp`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }));
  }
}
