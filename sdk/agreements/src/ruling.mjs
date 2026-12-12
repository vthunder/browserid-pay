// A sealed ruling — the `ruling` entry at `v: 2` (docs/specs/agreement-v1.md).
//
// On the record a ruling says only who won: `outcome` is `payee`, `payer` or
// `split`. The reasons, and for a split the amounts, are one JSON plaintext
// sealed twice with `sealed-mlkem768-v1` (./seal.mjs): to the paymaster's
// published `sealing_key`, and to a key both parties derive from the private
// terms they hold. `sealed.commitment` is the hash of the plaintext bytes, so
// each reader can check it was told what the others were told.
// Mirrors crates/chain/src/ruling.rs.
import { createHash, hkdfSync, randomBytes } from "node:crypto";
import { canonicalize } from "./jcs.mjs";
import { generateSealingKey, seal, open } from "./seal.mjs";

export const RULING_VERSION = 2;
const SCHEME = "sealed-mlkem768-v1";
const PARTIES_INFO = Buffer.from("agreement.v1 ruling seal");
const sha256 = (bytes) => "sha256:" + createHash("sha256").update(bytes).digest("hex");

class RulingError extends Error {
  constructor(code, message) { super(`${code}: ${message}`); this.code = code; }
}

/** Is this ruling entry a sealed one (`v >= 2`, or it carries `sealed`)? */
export const isSealedRuling = (entry) => !!entry && (entry.sealed !== undefined || entry.v >= RULING_VERSION);

/** What anyone may be shown of a ruling entry: `v`, `id`, `outcome`, `considered`. */
export function publicRuling(entry) {
  const out = {};
  for (const k of ["v", "id", "outcome", "considered"]) if (entry?.[k] !== undefined) out[k] = entry[k];
  return out;
}

/** The id a sealer names a published sealing key by: `sha256:` + hex over the raw key. */
export const sealingKeyId = (publicKeyB64) => sha256(Buffer.from(publicKeyB64, "base64url"));

/**
 * The key pair the parties' copy is sealed to. Its seed is
 * HKDF-SHA256(ikm = the terms' `salt`, salt = the agreement id,
 * info = "agreement.v1 ruling seal", 64 bytes): whoever holds the private
 * terms can derive it. `null` when the terms carry no salt.
 */
export function rulingKey(id, terms) {
  if (typeof terms?.salt !== "string" || !terms.salt) return null;
  return generateSealingKey(Buffer.from(hkdfSync("sha256", Buffer.from(terms.salt), Buffer.from(id), PARTIES_INFO, 64)));
}

/**
 * The entry an adjudicator writes. `plain` is the sealed plaintext
 * `{ v: 2, id, salt, outcome, split?, fee, reasoning, late_party, partial }`.
 * `partiesKey` is `rulingKey(id, terms).publicKey`, or absent for a public
 * proposal (its salt is on the record, so it gets no parties' copy);
 * `paymasterKey` is the `sealing_key` in the paymaster's listing.
 */
export function sealRuling(plain, considered, { partiesKey, paymasterKey }) {
  const bytes = Buffer.from(canonicalize(plain));
  const sealed = { scheme: SCHEME, commitment: sha256(bytes), paymaster: seal(bytes, paymasterKey), paymaster_key: sealingKeyId(paymasterKey) };
  if (partiesKey) sealed.parties = seal(bytes, partiesKey);
  return { v: RULING_VERSION, id: plain.id, outcome: plain.outcome, considered, sealed };
}

/**
 * Open one copy (`"parties"` | `"paymaster"`) of a sealed ruling for
 * agreement `id` and check it against what the entry says in public. Returns
 * the plaintext; throws with `code` `ruling_unreadable`,
 * `ruling_commitment_mismatch` or `ruling_contradiction`.
 */
export function openRuling(entry, id, copy, secretKey) {
  const sealed = entry?.sealed;
  if (!sealed || typeof sealed !== "object") throw new RulingError("ruling_unreadable", "the ruling carries no sealed part");
  if (sealed.scheme !== SCHEME) throw new RulingError("ruling_unreadable", `sealing scheme ${sealed.scheme} is not ${SCHEME}`);
  if (copy === "paymaster" && sealed.paymaster_key !== sealingKeyId(generateSealingKey(Buffer.from(secretKey, "base64url")).publicKey)) {
    throw new RulingError("ruling_unreadable", `sealed to the key ${sealed.paymaster_key}, not the current one`);
  }
  if (typeof sealed[copy] !== "string") throw new RulingError("ruling_unreadable", `the ruling carries no copy for the ${copy}`);
  let bytes;
  try { bytes = open(sealed[copy], secretKey); } catch { throw new RulingError("ruling_unreadable", `the ${copy} copy does not open`); }
  if (sealed.commitment !== sha256(bytes)) throw new RulingError("ruling_commitment_mismatch", "the sealed ruling does not hash to the commitment on the record");
  let plain;
  try { plain = JSON.parse(bytes.toString()); } catch { throw new RulingError("ruling_unreadable", `the ${copy} copy is not JSON`); }
  if (entry.id !== id || plain?.id !== id) throw new RulingError("ruling_contradiction", "the sealed ruling is for another agreement");
  if (!["payee", "payer", "split"].includes(plain.outcome) || plain.outcome !== entry.outcome) {
    throw new RulingError("ruling_contradiction", `the record says ${entry.outcome}; the sealed ruling says ${plain.outcome}`);
  }
  const zero = (s) => typeof s !== "string" || /^[0.]*$/.test(s);
  const split = plain.split ?? null;
  if (plain.outcome === "split" ? (!split || zero(split.payee) || zero(split.payer)) : split !== null) {
    throw new RulingError("ruling_contradiction", `the record says ${plain.outcome}; the sealed amounts say otherwise`);
  }
  return plain;
}

/**
 * A note on an evidence entry of a private agreement (a dispute's claim, a
 * response, a delivery's note), sealed to the same parties' key as a
 * ruling: the two agents and the adjudicator, who all hold the terms, can
 * read it; nobody else can. The plaintext is the canonical JSON
 * `{ note, salt }` (the salt keeps a short note from being guessed at its
 * commitment). Returns `{ sealed: { scheme, commitment, parties }, plain }`.
 */
export function sealNote(id, terms, note) {
  const key = rulingKey(id, terms);
  if (!key) throw new RulingError("terms_unknown", "the terms carry no salt, so the note cannot be sealed to the parties");
  const plain = { note, salt: randomBytes(16).toString("base64url") };
  const bytes = Buffer.from(canonicalize(plain));
  return { sealed: { scheme: SCHEME, commitment: sha256(bytes), parties: seal(bytes, key.publicKey) }, plain };
}

/** Open a sealed note with the terms; returns the plaintext `{ note, salt }` or throws. */
export function openNote(id, terms, sealed) {
  const key = rulingKey(id, terms);
  if (!key) throw new RulingError("terms_unknown", "no terms to open the note with");
  if (sealed?.scheme !== SCHEME || typeof sealed.parties !== "string") throw new RulingError("note_unreadable", "not a sealed note");
  let bytes;
  try { bytes = open(sealed.parties, key.secretKey); } catch { throw new RulingError("note_unreadable", "the note does not open"); }
  if (sealed.commitment !== sha256(bytes)) throw new RulingError("note_commitment_mismatch", "the note does not hash to its commitment");
  let plain;
  try { plain = JSON.parse(bytes.toString()); } catch { throw new RulingError("note_unreadable", "the note is not JSON"); }
  if (typeof plain?.note !== "string") throw new RulingError("note_unreadable", "the note carries no text");
  return plain;
}
