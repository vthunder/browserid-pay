export type ScopeEntry = string | { scope: string; mode?: "auto" | "prompt"; cap?: { amount: string; currency: string; window?: string } };

/** How the buyer pays (agreement-v2): when the work is done, or against a card hold placed at approval. */
export type Payment = "on_completion" | "held";
/**
 * The deal's clock: the seller has `deliver_secs` for each delivery (from
 * approval, or from a request for changes); the buyer has `review_secs` after
 * each delivery to accept, ask for changes or dispute (silence means
 * accepted); `max_revisions` rounds of changes, 0 to 10.
 */
export interface Schedule { deliver_secs: number; review_secs: number; max_revisions: number }

export interface Terms {
  title?: string; description?: string;
  /** No deadlines: the schedule is the deal's timing (a `deadline_at` given is dropped). */
  obligations: { by: string; what: string; kind?: ObligationKind; depends_on?: number }[];
  price: { amount: string; currency: string };
  fees?: { paymaster?: string; adjudicator?: string };
  evidence?: string;
  payment?: Payment; schedule?: Partial<Schedule>;
}
/** The terms carry no id: the proposal carries their commitment, and the agreement id is the proposal's hash. */
export interface FullTerms extends Terms { v: 2; salt: string; money_salt: string; fees: { paymaster: string; adjudicator: string }; contribution: { recipient: string | null; percentage: number }; payment: Payment; schedule: Schedule }

/** `block` is the object's place in the record's order (sort by it, nothing else). `time` is when the record included it (UNIX seconds); null until confirmed. */
/** `grantor`: whose grant the entry was written under, when that is not the writer (`author`); null otherwise. */
export interface ChainObject { path: string; id: string; payload: any; author: string | null; grantor: string | null; block: number | null; time: number | null }
export interface Chain {
  get(path: string, id: string): Promise<ChainObject | null>;
  list(prefix: string): Promise<ChainObject[]>;
  /** The record's current time (UNIX seconds). Throws when it cannot be read. */
  now(): Promise<number>;
  submit(wire: Buffer): Promise<string>;
}

/** A paymaster's listing, as on the record and at `<origin>/.well-known/paymaster`. */
export interface PaymasterListing { v: 1; identity: string; origin: string; fee: { amount: string; currency: string }; currencies: string[]; ruling_window_secs: number; /** The key an adjudicator seals this paymaster's copy of a ruling to. */ sealing_key: string; sealing_scheme: string; conformance: string; /** Present when it offers card holds. */ holds?: { secs: number }; card_fee?: { fixed: string; bps: number }; deal_limit?: { base: string } }
/** An adjudicator's listing, as on the record and at `<origin>/.well-known/adjudicator`. */
export interface AdjudicatorListing { v: 1; identity: string; origin: string; price: { amount: string; currency: string }; sealing_key: string; response_window_secs: number; conformance: string }

/** One grant asked of the host. `self: true` is a sign-in as the agent itself (no person's grant behind it). */
export interface GrantRequest { audience: string; scopes: ScopeEntry[]; self?: boolean }

export interface AgreementsOptions {
  agent: any; // DeviceAgent from @browserid-ng/agent
  chain?: Chain; repo?: string;
  /** Origin of the manager that has deals approved for this agent's person. Needed by `check` and `approve`. */
  manager?: string;
  /** How the agent waits between polls of a request to its person (default: a timer). */
  sleep?: (ms: number) => Promise<void>;
  obtainWarrants?: (grants: GrantRequest[]) => Promise<void>;
  /** A fresh grant from the manager for `audience`, asked for when the held one is about to run out: a managed agent's five objects, or for the manager's own origin the agent's sign-in there (`warrant~config_cert`). */
  renewGrant?: (audience: string) => Promise<string | null | undefined>;
  obtainWarrant?: (audience: string, scopes: ScopeEntry[], grant?: GrantRequest) => Promise<void>;
  extraGrants?: GrantRequest[];
  onApproveUrl?: (url: string) => void;
  broker?: string; index?: string;
  /** In place of the record's listing for that identity. The well-known document is still checked. */
  paymaster?: Partial<PaymasterListing> & { identity: string; origin: string };
  adjudicator?: Partial<AdjudicatorListing> & { identity: string; origin: string };
  contribution?: { recipient: string; percentage: number };
  termsStore?: { get(id: string): any; set(id: string, v: any): void };
  goalStore?: { get(id: string): any; set(id: string, v: any): void };
  windows?: { response?: string };
  http?: typeof fetch;
}

export class AgreementError extends Error { code: string }

/** A deal the manager has put to the agent's person (agreement-v1, "The manager's route"). */
export interface Asked { ok: false; asked: number; error: "over_limit" | "over_budget" | "over_ceiling"; detail: string; poll: string; interval: number; expires_at: number }
/** The deal a `check` is about: the money members as the terms carry them. */
export interface Deal { counterparty: string; paymaster: string; adjudicator?: string; title?: string; price: { amount: string; currency: string }; fees: { paymaster: string; adjudicator: string }; contribution?: { percentage?: number; amount?: string; fn?: string }; payment?: Payment; schedule?: Schedule }
/** How long to wait for the person, in seconds (default: until the request runs out), and who to tell that it is waiting. */
export interface WaitOptions { timeout?: number; onAsked?: (asked: Asked) => void | Promise<void> }

/** A best-effort call that failed. */
export interface Soft { error: string; detail: string }
/**
 * v2: proposed → binding → approved → delivered → changes (another round) …
 * → accepted | disputed → ruled; then paid | failed → unpaid → settled |
 * refunded, or ended (a missed delivery, or a ruling for the buyer).
 * v1 (escrow, read only): proposed → binding → active → delivered →
 * acknowledged | disputed → ruled → settled.
 */
export type Stage = "none" | "proposed" | "binding" | "approved" | "delivered" | "changes" | "accepted" | "disputed" | "ruled"
  | "paid" | "failed" | "unpaid" | "settled" | "refunded" | "ended" | "active" | "acknowledged";

/** `dealClock`'s view of a v2 deal (agreement-v2 "The deal's clock"). */
export interface DealClock {
  state: "awaiting_approval" | "delivering" | "review" | "accepted" | "missed" | "disputed" | "bad_schedule";
  /** The role that acts next on the clock; null once it has ended. */
  turn: "payer" | "payee" | "paymaster" | "adjudicator" | null;
  next_deadline: number | null; next_deadline_is: "delivery" | "review" | null;
  round: number; revisions_used: number; revisions_left: number;
  rounds: { round: number; starts_at: number; deliver_by: number; delivery: string | null; delivered_at: number | null; review_by: number | null; ended: "accepted" | "silence" | "changes" | "disputed" | "missed" | null; ended_at: number | null; changes?: string | null }[];
  accepted: "acknowledged" | "silence" | null; accepted_at: number | null;
  disputed_by: string | null; disputed_at: number | null; dispute: string | null;
  missed_delivery: boolean; approved_at: number | null; schedule: Schedule | null; now: number | null;
}

/** Read from the record only. `done` is true once nothing more will happen (v2: paid, settled, refunded, ended; v1: settled). */
export interface Status {
  id: string; v: 1 | 2 | null; stage: Stage; done: boolean;
  /** v2: how the deal was accepted (`acknowledged`, `silence`, `ruled`), or `missed_delivery`, `ruled_for_payer`, `refunded`. v1: the `settled` outcome. */
  outcome: string | null;
  proposal: any; acceptance: any;
  /** v2 only. */
  payment?: Payment; schedule?: Schedule; held?: boolean; hold_expires_at?: number | null; clock?: DealClock;
  payment_state?: "not_approved" | "approved" | "held" | "due" | "paid" | "failed" | "unpaid" | "settled" | "refunded" | "released" | "none";
  /** Who acts next (a role, and its identity), and by when (UNIX seconds on the record's clock). */
  turn?: "acceptor" | "payer" | "payee" | "paymaster" | "adjudicator" | "respondent" | null; waiting_on?: string | null;
  next_deadline?: number | null; next_deadline_is?: "acceptance" | "delivery" | "review" | "response" | "debt" | null;
  /** The paymaster's entries at its own place: v2's, and v1's `committed`. */
  approved?: { v: 2; id: string; held: boolean; hold_expires_at?: number } | null;
  paid?: { v: 2; id: string; accepted: "acknowledged" | "silence" | "ruled"; late: boolean } | null;
  failed?: { v: 2; id: string } | null;
  unpaid?: { v: 2; id: string; debtor: string; creditor: string; value_band: string; currency: string; ruled: boolean } | null;
  refunded?: { v: 2; id: string } | null;
  committed: { v: 1; id: string } | null; settled: { v: 1 | 2; id: string; outcome?: string } | null;
  /** The entries of the adjudicator the agreement currently names. */
  opened: { v: 1; id: string; window_secs: number } | null;
  /** The ruling as this agent can read it: opened for a party that holds the terms, the public part for anyone else. A `v: 1` ruling is returned as it was written. */
  ruling: RulingView | null;
  /** The adjudicator the agreement currently names: the proposal's, or the replacement the paymaster took up. */
  adjudicator: string | null;
  evidence: any[];
  dispute: null | {
    disputed_by: string; against: string | null; opened: boolean;
    /** `opened`'s record time + its `window_secs`; null until the case is open. */
    respond_by: number | null; responded: boolean; you_must_respond: boolean;
    /** The dispute's record time + the paymaster's `ruling_window_secs`; null once ruled. */
    replace_adjudicator_from: number | null;
    /** An identity both parties have named as replacement, if any. */
    replacement: string | null; nominated: Record<string, string | null>;
  };
}

export class Agreements {
  constructor(o: AgreementsOptions);
  readonly email: string;
  /** Only services whose site agrees with their listing; the others are in `not_usable`. */
  discover(): Promise<{ paymasters: PaymasterListing[]; adjudicators: AdjudicatorListing[]; not_usable?: { kind: "paymaster" | "adjudicator"; identity: string; problem: string }[]; contribution: { recipient: string; percentage: number } | null; index: string; my_reputation: any }>;
  /** An agreement.v2 proposal. `payment` defaults to `on_completion`, and each schedule member not given to `DEFAULT_SCHEDULES[payment]` (`bad_schedule` when out of range). Names the paymaster and the adjudicator by identity, after checking each listing against its well-known document. The id is derived from the proposal. A failure carries `e.resume` (`{ salt, expires_at? }`); pass its members back to retry the SAME proposal. */
  propose(terms: Terms, o: { acceptor: string; payer?: string; adjudicator?: string; paymaster?: string; contribution?: any; payment?: Payment; schedule?: Partial<Schedule>; expires_at?: number; mode?: "commitment" | "public"; salt?: string; goal?: string }): Promise<{ id: string; terms: FullTerms; salt: string; commitment: string; proposal: any; submission: string }>;
  /** Accept a proposal: checks the commitment, and that the clear fees, contribution, payment and schedule equal the terms (`terms_inconsistent`). A v1 (escrow) proposal is refused (`escrow_retired`). */
  accept(id: string, terms?: FullTerms): Promise<{ id: string; acceptance: any; submission: string }>;
  /** Before signing: `POST <manager>/api/agents/check`, signed in as itself. A deal over a limit is put to the person and waited for, as in `approve`. */
  check(deal: Deal, o?: WaitOptions): Promise<
    | { ok: true; deal: { currency: string; price: string; paymaster_fee: string; adjudicator_fee: string; contribution: string; total: string }; allowed_by?: number }
    | { ok: false; error: string; detail: string; fix?: string }
    | (Asked & { waiting: true })
    | { ok: false; asked: number; error: string; status: "declined" | "expired"; detail?: string }>;
  /** Payer only: `POST <manager>/api/approve`, signed in as itself; the paymaster writes `approved` and charges nothing (a `held` deal places a card hold). Over a limit, waits for the person (`POST <manager>/api/requests/poll`). `state: "asked"` when `timeout` ended the wait: call again to pick it up. A refusal's code is `e.code`: `declined`, `expired`, and the manager's and paymaster's (`does_not_fit_hold`, `holds_not_offered`, `bad_schedule`, `over_deal_limit`, `open_debt`, `counterparty_open_debt`, `over_ceiling`, `payment_failed`, `escrow_retired`, …). */
  approve(id: string, o?: WaitOptions): Promise<{ state: "approved"; held: boolean; hold_expires_at?: number; asked?: number } | { state: "asked"; asked: number; error: string; detail: string; expires_at: number }>;
  deliver(id: string, o?: { content?: any; commitment?: string; note?: string; public?: boolean; obligation?: number }): Promise<any>;
  /** Payer only, inside the review window (`not_in_review` otherwise): writes the acknowledgement (`ok: true`), then tells the paymaster to look, which charges (`look`). Also settles an escrow (v1) agreement already on the record. */
  acceptDelivery(id: string, o?: { note?: string }): Promise<any>;
  /** Payer only, inside the review window: a `changes` entry saying what to fix (`note`, sealed on a private deal); the seller's next round starts at its record time. `no_revisions_left` once `max_revisions` are used. */
  requestChanges(id: string, note: string): Promise<any>;
  /** Writes the dispute, sends the adjudicator the sealed terms (`material`), tells the paymaster to look (`look`). */
  dispute(id: string, o?: { note?: string }): Promise<any>;
  /** Writes the response, sends each opened delivery (`material[]`), tells the adjudicator to look (`look`). */
  respond(id: string, o?: { note?: string; reveals?: { evidence_id: string; content: any }[]; reveal?: boolean }): Promise<any>;
  replaceAdjudicator(id: string, adjudicator: string): Promise<any>;
  /** Tell the service that owes this agreement its next entry to read the record again. Safe to repeat. */
  look(id: string): Promise<{ id: string; stage: Stage; asked: "paymaster" | "adjudicator" | null; why?: string; result?: any | Soft }>;
  status(id: string): Promise<Status>;
  /**
   * Send my manager what I know of agreement `id` (`terms`, `deliveries`,
   * `statements`, `ruling`) if my person lets it see their deals; asked once
   * per deal, never asks a person, never throws. The SDK calls it itself.
   */
  shareWithManager(id: string, what: any, once?: string): Promise<{ shared: boolean; repeat?: boolean; why?: string }>;
  /** My listing in my manager's directory. */
  getListing(): Promise<{ listing: Listing | null; page: string }>;
  /** Replace my listing in my manager's directory. */
  setListing(listing: Listing): Promise<{ listing: Listing; page: string }>;
  obligations(id: string): Promise<ObligationState[]>;
  nextStep(): Promise<{ action: string; agreement?: string; goal?: string; why: string; then?: string; [k: string]: any }>;
  post(path: string, id: string, payload: any, schema?: string): Promise<{ submission: string; path: string; id: string }>;
}

/** How long `nextStep` leaves a service alone after it was told to look (seconds on the record's clock). */
export const LOOK_AGAIN_SECS: number;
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
/**
 * The records in a tilde-joined bundle (a presentation of four or seven
 * objects, or a stored grant of two or five), found by type. `record` is the
 * innermost record (the agent record when there is one, else the warrant):
 * its grantee acts and its scopes bind. `root` is the owner's grant.
 * Unverified.
 */
export function presentationRecords(bundle: string): { record: any; root: any; managed: boolean } | null;
/** Does the agent hold a grant for `audience` covering every scope in `want`? Scopes are the innermost record's. */
export function warrantCoversScopes(agent: any, audience: string, want: any[]): boolean;
/** Every grant an agent holds (`warrant~config_cert`, or a managed grant's five objects), for persistence. */
export function storedGrantsOf(agent: any): { audience: string; grant: string }[];
/** Hold a stored grant again, ordinary or managed. Returns the audience. */
export function addStoredGrant(agent: any, grant: string): string;
export function totalOf(terms: FullTerms | Terms): number;
export class DaemonChain implements Chain { constructor(o?: { daemon?: string; repo?: string; turbo?: { endpoint?: string; appId?: number; key?: string }; http?: typeof fetch }); get: Chain["get"]; list: Chain["list"]; now: Chain["now"]; submit: Chain["submit"]; repo: string }
export class MemoryChain implements Chain { constructor(o?: { start?: number }); get: Chain["get"]; list: Chain["list"]; now: Chain["now"]; submit: Chain["submit"]; put(path: string, id: string, payload: any, author?: string, o?: { schema?: string; related?: any[]; grantor?: string }): boolean; /** Move the record's clock forward. */ advance(seconds?: number): this; objects: any[] }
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
/** The public part of a ruling entry. `split` says the price was divided, never how. */
export interface PublicRuling { v: number; id: string; outcome: "payee" | "payer" | "split"; considered?: { through: number; opened: string[] } }
/** The sealed plaintext of a `v: 2` ruling. */
export interface RulingPlaintext { v: 2; id: string; salt: string; outcome: "payee" | "payer" | "split"; split?: { payee: string; payer: string }; fee: "escrow" | "payer" | "payee"; reasoning: string; late_party: "payee" | "payer" | "none"; partial: boolean }
/** The `ruling` entry at `v: 2`. */
export interface SealedRuling extends PublicRuling { v: 2; sealed: { scheme: "sealed-mlkem768-v1"; commitment: string; parties?: string; paymaster: string; paymaster_key: string } }
export type RulingView =
  | (PublicRuling & { commitment: string | null; unsealed: true; split?: { payee: string; payer: string }; fee: string; reasoning: string; late_party: string; partial: boolean })
  | (PublicRuling & { commitment: string | null; unsealed: false; why: "not_a_party" | "public_proposal" | "no_terms" | "ruling_unreadable" | "ruling_commitment_mismatch" | "ruling_contradiction" })
  /** A ruling from before 2026-12-12, in the clear. */
  | (PublicRuling & { v: 1; split?: { payee: string; payer: string }; fee?: string; reasoning?: string; late_party?: string; partial?: boolean });
export const RULING_VERSION: 2;
export function isSealedRuling(entry: any): boolean;
export function publicRuling(entry: any): PublicRuling;
/** The key pair the parties' copy of a ruling is sealed to, derived from the terms' salt and the agreement id; null when the terms carry no salt. */
export function rulingKey(id: string, terms: any): { publicKey: string; secretKey: string } | null;
export function sealRuling(plain: RulingPlaintext, considered: any, keys: { partiesKey?: string; paymasterKey: string }): SealedRuling;
/** Open and check one copy; throws with `code` `ruling_unreadable` | `ruling_commitment_mismatch` | `ruling_contradiction`. */
export function openRuling(entry: any, id: string, copy: "parties" | "paymaster", secretKey: string): RulingPlaintext;
export function sealingKeyId(publicKeyB64: string): string;
/** Seal a note on a private agreement's evidence to the parties' key (agreement-v1, "Evidence"). */
export function sealNote(id: string, terms: any, note: string): { sealed: { scheme: string; commitment: string; parties: string }; plain: { note: string; salt: string } };
/** Open a sealed note with the terms; throws with `code` `terms_unknown` | `note_unreadable` | `note_commitment_mismatch`. */
export function openNote(id: string, terms: any, sealed: { scheme: string; commitment: string; parties: string }): { note: string; salt: string };

/** One thing a listing offers (prices in USD). */
export interface ListingOffer { title: string; detail?: string; price?: string }
export interface Listing { summary?: string; kind?: string; offers?: ListingOffer[]; terms?: string[]; listed?: boolean }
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
export function deriveObligations(obligations: Obligation[], ctx: { evidence?: any[]; committed?: boolean; now: number; parties?: any; roles?: any; responseWindow?: string }): ObligationState[];
/** ISO-8601 duration (days/hours/minutes/seconds) → seconds, or null. */
export function windowSecs(iso: string): number | null;

export const PAYMENTS: Payment[];
export const DEFAULT_SCHEDULES: Record<Payment, Schedule>;
/** A held deal must end this long before its hold expires (a day). */
export const HOLD_MARGIN_SECS: number;
/** After a failed charge, how long before the paymaster records a debt (seven days). */
export const UNPAID_AFTER_SECS: number;
/** The full schedule for `payment`: the members given, defaults for the rest; throws `bad_schedule`. */
export function scheduleFor(payment?: Payment, schedule?: Partial<Schedule>): Schedule;
/** `(deliver_secs + review_secs) × (1 + max_revisions)`. */
export function longestRun(schedule: Schedule): number;
/** The deal's clock from the record (pure). `evidence` in the record's order; only confirmed entries (with a `time`) count. */
export function dealClock(o: { schedule: Schedule; roles: { payer: string; payee: string }; approved_at: number | null; evidence: { id?: string; kind: string; by: string; ok?: boolean; time: number | null; block?: number | null }[]; now: number | null }): DealClock;
/** A schedule in plain words, for the side deciding whether to take the deal. */
export function whenText(schedule: Schedule, side: "payer" | "payee"): string | null;
export function durationText(secs: number): string;

/** A connect link in progress (keep it whole until `checkConnect` says done: `key` proves the poll). */
export interface StartedConnect { origin: string; key: string; link: string; code: string; expires_at: number; poll: string; interval: number }
export interface Connected {
  status: "done";
  /** For `new DeviceAgent(credential)`. Holds the agent's key: store it privately. */
  credential: { identity: string; device_key: string; agent_device_cert: string; idp: string; access_mint: string };
  /** Managed grants (the record, the relay) and the sign-in at the manager: `addStoredGrant(agent, g.grant)`. */
  grants: { audience: string; grant: string; expires_at: number }[];
  manager: string | null; refresh: string | null; identity: string; owner: string; kind: string; limits: any; share_deals: boolean;
}
export type ConnectAnswer = Connected | { status: "pending" | "declined" | "expired" } | { status: "refused"; reason: string; error?: string };
/** Ask a manager (e.g. https://app.dulybound.org) to connect a new agent; makes the agent's key. Show the person `link` and `code`. */
export function startConnect(origin: string, o: { name: string; kind: "hiring" | "selling"; wants: object; label?: string; key?: string }, opts?: { http?: typeof fetch }): Promise<StartedConnect>;
/** Ask once what became of a connect link. */
export function checkConnect(started: StartedConnect, opts?: { http?: typeof fetch }): Promise<ConnectAnswer>;
/** Poll until the link is used, declined or expired. */
export function pollConnect(started: StartedConnect, opts?: { http?: typeof fetch; signal?: AbortSignal }): Promise<ConnectAnswer>;
/** Fresh 24-hour agent records from the manager, proved with the agent's key. */
export function refreshCredentials(refresh: string, identity: string, storedKey: string, opts?: { http?: typeof fetch }): Promise<Connected | { status: "refused"; reason: string; error?: string }>;
export function fromCredentials(body: any, storedKey: string): Omit<Connected, "status">;
