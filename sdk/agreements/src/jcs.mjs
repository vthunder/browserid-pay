// RFC 8785 (JSON Canonicalization Scheme): sorted object keys (by UTF-16 code
// units), no whitespace, ES6 number serialization, JSON string escaping. Enough
// for agreement terms (strings, integers, decimal strings, small floats).
import { createHash } from "node:crypto";

export function canonicalize(value) {
  if (value === null || typeof value === "boolean") return JSON.stringify(value);
  if (typeof value === "number") {
    if (!Number.isFinite(value)) throw new TypeError("JCS: non-finite number");
    return Object.is(value, -0) ? "0" : JSON.stringify(value);
  }
  if (typeof value === "string") return JSON.stringify(value);
  if (Array.isArray(value)) return "[" + value.map((v) => canonicalize(v === undefined ? null : v)).join(",") + "]";
  if (typeof value === "object") {
    const keys = Object.keys(value).filter((k) => value[k] !== undefined).sort(cmpUtf16);
    return "{" + keys.map((k) => JSON.stringify(k) + ":" + canonicalize(value[k])).join(",") + "}";
  }
  throw new TypeError(`JCS: cannot serialize ${typeof value}`);
}

function cmpUtf16(a, b) {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    const d = a.charCodeAt(i) - b.charCodeAt(i);
    if (d) return d;
  }
  return a.length - b.length;
}

export const sha256hex = (bytes) => createHash("sha256").update(bytes).digest("hex");

/** `sha256:<hex>` over the canonical form of `value`. */
export function commitment(value) {
  return "sha256:" + sha256hex(Buffer.from(canonicalize(value), "utf8"));
}

// ---- the terms' commitment (agreement-v1, "Terms") -----------------------------
//
// The terms are one flat object, read as two parts for the commitment, each
// with its own salt. One value is signed, so both parts are agreed or neither
// is. The paymaster is given the money part and the rest's hash: it checks the
// price it charges against what both parties signed without reading what the
// deal is about. Mirrors crates/chain/src/terms.rs.

/**
 * The members of the terms that make up the money part: v1's, and v2's
 * `payment` and `schedule` (agreement-v2.md "Terms"). One list for both
 * versions, as crates/chain/src/terms.rs has it: a member a version does not
 * use is simply absent.
 */
export const MONEY_KEYS = ["price", "fees", "contribution", "latest_deadline_at", "payment", "schedule"];

/** `{ money, rest }` for flat terms. */
export function termsParts(terms) {
  const money = { v: terms.v, salt: terms.money_salt };
  for (const k of MONEY_KEYS) if (terms[k] !== undefined) money[k] = terms[k];
  const rest = { ...terms };
  delete rest.money_salt;
  for (const k of MONEY_KEYS) delete rest[k];
  return { money, rest };
}

/** The commitment from the two parts' hashes. */
export const combineParts = (money_hash, rest_hash) => commitment({ money: money_hash, rest: rest_hash });

/** The commitment over flat terms. */
export function termsCommitment(terms) {
  const { money, rest } = termsParts(terms);
  return combineParts(commitment(money), commitment(rest));
}

// ---- the agreement's id (agreement-v1, "The id") --------------------------------
//
// The id is the hash of the proposal, so two different proposals can never
// share one and anyone holding a proposal can check it sits under the right id.
// The proposal payload itself carries no `id` member. Mirrors the Rust services.

/** `agr_` + base64url (no padding) of sha256 over the canonical proposal payload. */
export function agreementId(proposalPayload) {
  return "agr_" + createHash("sha256").update(canonicalize(proposalPayload), "utf8").digest("base64url");
}

/** Is `id` shaped like an agreement id: `agr_` and 43 base64url characters? */
export const isAgreementId = (id) => typeof id === "string" && /^agr_[A-Za-z0-9_-]{43}$/.test(id);
