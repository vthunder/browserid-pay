export type ScopeEntry = string | { scope: string; mode?: "auto" | "prompt"; cap?: { amount: string; currency: string; window?: string }; counterparties?: string[]; max_duration?: string };

export interface Terms {
  title?: string; description?: string;
  /** `deadline_at`: UNIX seconds on the record's clock. Defaulted from the record's now when absent. */
  obligations: { by: string; what: string; deadline_at?: number }[];
  price: { amount: string; currency: string };
  fees?: { paymaster?: string; adjudicator?: string };
  evidence?: string;
}
/** The terms carry no id: the proposal carries their commitment, and the agreement id is the proposal's hash. */
export interface FullTerms extends Terms { v: 1; salt: string; money_salt: string; latest_deadline_at?: number; fees: { paymaster: string; adjudicator: string }; contribution: { recipient: string | null; percentage: number } }

/** `block` is the object's place in the record's order (sort by it, nothing else). `time` is when the record included it (UNIX seconds); null until confirmed. */
export interface ChainObject { path: string; id: string; payload: any; author: string | null; block: number | null; time: number | null }
export interface Chain {
  get(path: string, id: string): Promise<ChainObject | null>;
  list(prefix: string): Promise<ChainObject[]>;
  /** The record's current time (UNIX seconds). Throws when it cannot be read. */
  now(): Promise<number>;
  submit(wire: Buffer): Promise<string>;
}

export interface AgreementsOptions {
  agent: any; // DeviceAgent from @browserid-ng/agent
  chain?: Chain; repo?: string;
  verify?: (presentation: string, audience: string) => Promise<{ ok: boolean; email?: string; grantee?: string; scopes?: ScopeEntry[]; reason?: string }>;
  obtainWarrant?: (audience: string, scopes: ScopeEntry[]) => Promise<void>;
  onApproveUrl?: (url: string) => void;
  broker?: string;
  paymaster?: { origin: string; identity?: string; price?: { amount: string; currency: string } };
  adjudicator?: { identity: string; origin?: string; sealing_key?: string; price?: { amount: string; currency: string } };
  contribution?: { recipient: string; percentage: number };
  http?: typeof fetch;
}

export class AgreementError extends Error { code: string }

export class Agreements {
  constructor(o: AgreementsOptions);
  readonly email: string;
  discover(): Promise<{ paymasters: any[]; adjudicators: any[]; contribution: { recipient: string; percentage: number } | null }>;
  /** The id is derived from the proposal. A failure carries `e.resume` (`{ salt, expires_at?, default_deadline_at? }`); pass its members back to retry the SAME proposal. */
  propose(terms: Terms, o: { acceptor: string; payer?: string; adjudicator?: any; paymaster?: any; contribution?: any; expires_at?: number; mode?: "commitment" | "public"; salt?: string; default_deadline_at?: number }): Promise<{ id: string; terms: FullTerms; salt: string; commitment: string; proposal: any; sealed_terms: string | null; submission: string }>;
  accept(id: string, terms?: FullTerms): Promise<{ id: string; acceptance: any; submission: string }>;
  fund(id: string): Promise<any>;
  deliver(id: string, o?: { content?: any; commitment?: string; note?: string; public?: boolean }): Promise<any>;
  settle(id: string, o?: { note?: string }): Promise<any>;
  dispute(id: string, o?: { note?: string }): Promise<any>;
  status(id: string): Promise<{ id: string; stage: string; proposal: any; acceptance: any; lock: any; ruling: any; evidence: any[]; escrow: any }>;
  post(path: string, id: string, payload: any, schema?: string): Promise<{ submission: string; path: string; id: string }>;
}

export function contractAudience(id: string, repo?: string): string;
/** `/agreements/<id>/`: everything about one agreement. Throws `bad_id` unless `id` is `agr_` + 43 base64url characters. */
export function agreementPath(id: string): string;
/** `/agreements/<id>/<writer>/`: one writer's own place; only that writer may create there. */
export function writerPath(id: string, writer: string): string;
/** `/agreements/<id>/<writer>/evidence/`. */
export function evidencePath(id: string, writer: string): string;
/** `agr_` + base64url(sha256(JCS(proposal payload))), 47 characters. The proposal payload has no `id` member. */
export function agreementId(proposalPayload: any): string;
export function isAgreementId(id: unknown): boolean;
/** The record's rule for `/agreements/`: a write is allowed only at `/agreements/<id>/<author>/…`. */
export function agreementWriteAllowed(path: string, author: string): boolean;
export function totalOf(terms: FullTerms | Terms): number;
export class DaemonChain implements Chain { constructor(o?: { daemon?: string; repo?: string; turbo?: { endpoint?: string; appId?: number; key?: string }; http?: typeof fetch }); get: Chain["get"]; list: Chain["list"]; now: Chain["now"]; submit: Chain["submit"]; repo: string }
export class MemoryChain implements Chain { constructor(o?: { start?: number }); get: Chain["get"]; list: Chain["list"]; now: Chain["now"]; submit: Chain["submit"]; put(path: string, id: string, payload: any, author?: string): void; /** Move the record's clock forward. */ advance(seconds?: number): this; objects: any[] }
export const CHAIN_DEFAULTS: { daemon: string; repo: string; turbo: { endpoint: string; appId: number } };
export function buildEnvelope(m: any): { wire: Buffer; headers: Record<string, string> };
export function parseEnvelope(wire: Buffer | Uint8Array): { headers: Record<string, string>; payload: Buffer };
/** A typed key (`<algorithm>:<base64url>`) in its on-chain form (`<algorithm>:<hex>`). */
export function chainKey(typedKey: string): string;
export function canonicalize(v: any): string;
export function commitment(v: any): string;
/** The terms read as the two parts the commitment covers. The paymaster is shown `money` and the hash of `rest`. */
export function termsParts(terms: FullTerms): { money: any; rest: any };
/** The agreement commitment: one hash over the two parts' hashes. */
export function termsCommitment(terms: FullTerms): string;
export function combineParts(money_hash: string, rest_hash: string): string;
export const MONEY_KEYS: string[];
export function seal(plaintext: string | Buffer, recipientPublicKeyB64: string): string;
export function open(sealed: string, recipientSecretKeyB64: string): Buffer;
export function generateSealingKey(): { publicKey: string; secretKey: string };

// ---- evidence patterns (docs/specs/evidence-patterns.md) ----
export type ObligationKind = "input" | "deliverable" | "payment";
export interface Obligation { by: string; what: string; deadline_at?: number; kind?: ObligationKind; depends_on?: number }
/** All `*_at` values are UNIX seconds on the record's clock. */
export interface ObligationState extends Obligation {
  index: number; kind: ObligationKind; effective_deadline_at: number | null;
  state: "met" | "pending" | "late" | "blocked" | "handed_off" | "delivered" | "unanswered" | "contested"; met_at: number | null; response_due_at?: number | null; dispute_right: string | null;
}
export function contentCommitment(content: unknown): string;
export function deriveObligations(obligations: Obligation[], ctx: { evidence?: any[]; lock?: boolean; now: number; parties?: any; roles?: any; responseWindow?: string }): ObligationState[];
/** ISO-8601 duration (days/hours/minutes/seconds) → seconds, or null. */
export function windowSecs(iso: string): number | null;
