// The five verbs (plus fund and status). Wire shapes: docs/specs/agreement-v1.md.
import { randomBytes, createHash } from "node:crypto";
import { canonicalize, commitment, sha256hex, termsParts, termsCommitment, agreementId, isAgreementId } from "./jcs.mjs";
import { buildEnvelope, chainKey } from "./envelope.mjs";
import { seal } from "./seal.mjs";
import { scopeEntryEq } from "@browserid-ng/agent";
import { DaemonChain, DEFAULTS } from "./chain.mjs";

const AGREEMENT_SCOPE = "contract:agreement";
// `/u/<email>/**` since the namespace move (browserid-pay-4v59) — the old
// `/<email>/**` no longer matches anything we write. `/communities/**` lets an
// agent take part in the forum: post, reply, and self-issue its membership.
export const CHAIN_SCOPES = (email) => [
  "action:post",
  "path:/agreements/**",
  `path:/u/${email}/**`,
  "path:/communities/**",
];

export const contractAudience = (id, repo = DEFAULTS.repo) => `${collectionAudience(repo)}/${id}`;
/**
 * The audience a STANDING agreement warrant names: the agreements collection on
 * the ledger, not one agreement and not one paymaster. A grant here covers every
 * agreement its parameters admit, so the human approves the shape of the deals
 * once instead of each deal. Per-agreement warrants remain valid and are
 * preferred when held — a blanket grant for small agreements plus a one-off
 * approval for a large one is the intended combination.
 */
/**
 * How long the recipient has to respond to a delivery before silence is taken
 * as acceptance. A ledger default; an agreement may set its own in the terms.
 * Short enough that withholding cannot stall, long enough for a human to look.
 */
/**
 * How long after a delivery the recipient has, BEFORE the agreement's own
 * deadline, to ask for a retry.
 *
 * Its purpose is not to give the recipient time to look — it is to let a
 * deliverer who finished early be paid early. The governing clock is
 * `min(the obligation's deadline, anchor delivery + this)`, so it can only ever
 * pull the deadline IN, never push it out: delivering thirty minutes before the
 * deadline does not buy an extra hour.
 *
 * Fixed by the protocol, not negotiated (browserid-pay-b3gq).
 */
export const DEFAULT_RESPONSE_WINDOW = "PT1H";
/** An obligation with no deadline of its own. Everything needs a bound. */
export const DEFAULT_OBLIGATION_DEADLINE = "P7D";
/** How long a proposal stands before it can no longer be accepted. */
export const DEFAULT_PROPOSAL_EXPIRY = "PT6H";

/** ISO-8601 duration → seconds. Days/hours/minutes/seconds only. */
export function windowSecs(iso) {
  const m = /^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$/.exec(String(iso || ""));
  if (!m || !m.slice(1).some(Boolean)) return null;
  const [d, h, mi, sec] = m.slice(1).map((x) => Number(x || 0));
  return d * 86400 + h * 3600 + mi * 60 + sec;
}

export const collectionAudience = (repo = DEFAULTS.repo) => `${repo.replace(/\/+$/, "")}/agreements`;
/** Everything about one agreement sits under here; nothing is written here directly. */
export function agreementPath(id) {
  if (!isAgreementId(id)) throw new AgreementError("bad_id", `not an agreement id: ${id}`);
  return `/agreements/${id}/`;
}
/**
 * One writer's own place in an agreement. `writer` is its record identity,
 * used as one path segment. Only that writer may create here, so an entry is
 * read at its writer's place and nowhere else: the proposal and acceptance at
 * their party's, the lock at the paymaster's, the ruling at the adjudicator's.
 */
export function writerPath(id, writer) {
  if (typeof writer !== "string" || !writer || writer.includes("/")) throw new AgreementError("bad_writer", `not a record identity: ${writer}`);
  return `${agreementPath(id)}${writer}/`;
}
/** Where one party's evidence for an agreement goes. */
export const evidencePath = (id, writer) => `${writerPath(id, writer)}evidence/`;
const nowS = () => Math.floor(Date.now() / 1000);
const money = (s) => {
  const m = /^(\d+)(?:\.(\d{1,2}))?$/.exec(String(s ?? ""));
  if (!m) throw new Error(`bad amount: ${s}`);
  return Number(m[1]) * 100 + Number((m[2] || "0").padEnd(2, "0"));
};
const fmt = (minor) => `${Math.floor(minor / 100)}.${String(minor % 100).padStart(2, "0")}`;

// Provider listings live at `/providers/<kind>/<identity>/` with ID `listing`
// (agreement-v1.md "Providers"): the identity is a path segment because the
// root policy's grant patterns match paths, not ids. A prefix list of
// `/providers/<kind>/` returns every listing; keep only the `listing` objects
// whose identity matches their path segment (a listing under someone else's
// segment is unauthorized on chain, but a lenient reader could still see it).
function listings(objs) {
  return objs
    .filter((o) => o.id === "listing" && o.payload && typeof o.payload === "object")
    .filter((o) => o.path.endsWith(`/${o.payload.identity}/`))
    .map((o) => o.payload);
}
// The daemon's list route returns metadata only (no payload); fetch each
// listing object before filtering. A list entry that already carries a
// payload (the demo's stub daemon) is used as is.
async function listingsOf(chain, prefix) {
  return listings(await withPayloads(chain, (await chain.list(prefix)).filter((o) => o.id === "listing")));
}
async function withPayloads(chain, entries) {
  const full = await Promise.all(entries.map(async (o) => (o.payload && typeof o.payload === "object") ? o : chain.get(o.path, o.id).catch(() => null)));
  return full.filter(Boolean);
}
const sameOrigin = (a, b) => typeof a === "string" && typeof b === "string" && a.replace(/\/+$/, "") === b.replace(/\/+$/, "");

export class AgreementError extends Error {
  constructor(code, message) { super(message ? `${code}: ${message}` : code); this.code = code; }
}

/**
 * @param {object} o
 * @param {DeviceAgent} o.agent     from @browserid-ng/agent (email, deviceCert, addGrant, assertionFor, assertionWithAccessKey)
 * @param {object} [o.chain]        { get, list, submit } — default DaemonChain
 * @param {function} o.verify       async (presentation, audience) => { ok, email, grantee, scopes, reason }
 * @param {function} [o.obtainWarrants] async (grants: [{audience, scopes}]) => void — file ONE consent request for all of them (default: requestWarrants at the broker + onApproveUrl)
 * @param {function} [o.obtainWarrant] single-grant variant (mapped over the bundle when given instead)
 * @param {function} [o.onApproveUrl]
 * @param {string} [o.broker]
 * @param {object} [o.paymaster]    { origin } override discovery
 * @param {object} [o.adjudicator]  { identity, origin, sealing_key, price } override discovery
 * @param {object} [o.contribution] { recipient, fn?, amount?, percentage } override /sys/contribution
 * @param {function} [o.http]
 */
export class Agreements {
  constructor(o) {
    if (!o?.agent) throw new Error("agent required");
    this.agent = o.agent;
    this.http = o.http || fetch;
    this.chain = o.chain || new DaemonChain({ http: this.http });
    this.repo = o.repo || this.chain.repo || DEFAULTS.repo;
    this.verify = o.verify || defaultVerify(this.http);
    this.broker = o.broker || "https://browserid.me";
    // The indexer whose scorecards reputation-gated grants default to.
    this.index = (o.index || DEFAULTS.index || "https://index.dsp.fyi").replace(/\/+$/, "");
    this.onApproveUrl = o.onApproveUrl || ((u) => console.error(`APPROVE: ${u}`));
    // Extra grants a host wants on the SAME agreement card (e.g. the relay's
    // `message` scope), so a run is one card per agent per agreement.
    this.extraGrants = o.extraGrants || [];
    // One consent card per agreement: every grant an agreement needs is filed
    // as ONE request (`obtainWarrants(grants)`); `obtainWarrant` is the
    // single-grant shim. A caller-supplied single-grant hook is mapped.
    this.obtainWarrants = o.obtainWarrants
      || (o.obtainWarrant ? async (grants) => { for (const g of grants) await o.obtainWarrant(g.audience, g.scopes); } : (grants) => defaultObtainWarrants(this, grants));
    this.obtainWarrant = (aud, scopes) => this.obtainWarrants([{ audience: aud, scopes }]);
    this.overrides = { paymaster: o.paymaster, adjudicator: o.adjudicator, contribution: o.contribution };
    this.terms = o.termsStore || new Map(); // id -> { terms, salt }
    // What this agent is TRYING to do, independent of any agreement. Local and
    // persisted by the host (never sent anywhere): intent is the human's, and
    // an agent that forgets it between ticks cannot run a loop.
    this.goals = o.goalStore || new Map(); // goal id -> record
    // Timing is fixed by the protocol, not negotiated — a window the proposer
    // picks is a window an attacker tunes. These override the defaults LOCALLY
    // (tests, and a deployment that wants a different tempo); they are not
    // published, so a counterparty cannot set yours. Both sides should use the
    // same values or their views of whose turn it is will drift.
    this.windows = { response: DEFAULT_RESPONSE_WINDOW, ...(o.windows || {}) };
  }

  get email() { return this.agent.email; }

  // ---- discovery -----------------------------------------------------------

  async discover() {
    const [cust, adj, contrib] = await Promise.all([
      this.overrides.paymaster ? [this.overrides.paymaster] : listingsOf(this.chain, "/providers/paymasters/"),
      this.overrides.adjudicator ? [this.overrides.adjudicator] : listingsOf(this.chain, "/providers/adjudicators/"),
      this.overrides.contribution ? this.overrides.contribution : this.chain.get("/sys/", "contribution").then((o) => o?.payload || null),
    ]);
    const me = await this.reputationOf(this.email).catch(() => null);
    return {
      paymasters: cust, adjudicators: adj,
      contribution: contrib
        ? normalizeContribution({
            recipient: contrib.recipient,
            fn: contrib.fn,
            amount: contrib.suggested_amount ?? contrib.amount,
            percentage: contrib.suggested_percentage ?? contrib.percentage ?? 0,
          })
        : null,
      index: this.index,
      my_reputation: me ? { score: me.score, n_counterparty_accounts: me.n_counterparty_accounts, formula: me.formula, indexer: this.index } : null,
    };
  }

  // ---- chain writes ----------------------------------------------------------

  async #ensureChainWarrant() {
    const aud = this.repo;
    const want = CHAIN_SCOPES(this.email);
    // Check the SCOPES, not just the audience. Holding *a* warrant for this
    // ledger says nothing about whether it covers what we are about to write:
    // when the scope list widened (the `/u/` namespace move, then
    // `/communities/**` for the forum), every existing agent kept its old,
    // narrower warrant and silently failed — and the daemon reports an
    // uncovered path as "signer carries no valid attribution", which reads
    // like a broken identity rather than a missing permission.
    if (!warrantCoversScopes(this.agent, aud, want)) await this.obtainWarrant(aud, want);
  }

  async post(path, id, payload, schema, opts = {}) {
    await this.#ensureChainWarrant();
    const { presentation, accessKey } = await this.agent.assertionWithAccessKey(this.repo);
    const body = Buffer.from(JSON.stringify(payload));
    const { wire } = buildEnvelope({
      action: "post", path, id, payload: body, schema,
      owner: opts.owner, hlc: opts.hlc, related: opts.related,
      authCert: presentation, publicKeyHex: chainKey(accessKey.publicKey),
      sign: (bytes) => accessKey.signRaw(bytes),
    });
    const submission = await this.chain.submit(wire);
    return { submission, path, id };
  }

  // ---- contract warrants -----------------------------------------------------

  /**
   * Everything this agreement will ask the human for, in ONE card: the
   * per-contract grant, the standing ledger-write grant (first agreement
   * only), and the adjudicator's audience (so a later dispute needs no card).
   */
  async #contractWarrant(id, totalMinor, currency, counterparty, adjudicatorOrigin, minReputation) {
    const aud = contractAudience(id, this.repo);
    const standing = collectionAudience(this.repo);
    const held = this.agent.warrantedAudiences();
    const grants = [];
    // Prefer authority already held, narrowest first: a one-off approval for
    // THIS agreement beats a blanket one, and either beats asking again. The
    // paymaster re-checks the grant's cap and counterparties at lock, so
    // reaching for the standing warrant here is a convenience, not a bypass —
    // if it does not actually cover this deal the lock refuses and the agent
    // can ask for a one-off.
    if (!held.includes(aud) && held.includes(standing)) {
      if (adjudicatorOrigin && !held.includes(adjudicatorOrigin)) grants.push({ audience: adjudicatorOrigin, scopes: ["dispute"] });
      if (!held.includes(this.repo)) grants.push({ audience: this.repo, scopes: CHAIN_SCOPES(this.email) });
      for (const g of this.extraGrants) if (!held.includes(g.audience)) grants.push(g);
      if (grants.length) await this.obtainWarrants(grants);
      return this.agent.assertionFor(standing);
    }
    if (!held.includes(aud)) {
      // A reputation-gated grant names a threshold at an indexer instead of
      // (or as well as) the counterparty: "any agent rated ≥ N at …".
      const entry = { scope: AGREEMENT_SCOPE, cap: { amount: fmt(totalMinor), currency } };
      if (minReputation) entry.min_reputation = { indexer: (minReputation.indexer || this.index).replace(/\/+$/, ""), score: Math.round(Number(minReputation.score)) };
      if (!minReputation || minReputation.also_counterparty) entry.counterparties = [counterparty];
      grants.push({ audience: aud, scopes: [entry] });
    }
    if (!held.includes(this.repo)) grants.push({ audience: this.repo, scopes: CHAIN_SCOPES(this.email) });
    if (adjudicatorOrigin && !held.includes(adjudicatorOrigin)) grants.push({ audience: adjudicatorOrigin, scopes: ["dispute"] });
    for (const g of this.extraGrants) if (!held.includes(g.audience)) grants.push(g);
    if (grants.length) await this.obtainWarrants(grants);
    return this.agent.assertionFor(aud);
  }

  /**
   * Ask the human once for a STANDING agreement grant, so later agreements need
   * no card at all. `cap` is the ceiling across every agreement in `window`
   * (an ISO-8601 duration, rolling from the warrant's issue time), not per
   * agreement. `counterparties` may name identities, `"*@domain"`, or `"*"`.
   *
   * Deliberately explicit: nothing requests this implicitly, because the card
   * it produces is much broader than a single agreement's.
   */
  async requestStandingConsent({ cap, window, counterparties, min_reputation, max_duration } = {}) {
    if (!cap?.amount || !cap?.currency) throw new AgreementError("bad_request", "a standing grant needs cap { amount, currency }");
    const aud = collectionAudience(this.repo);
    if (this.agent.warrantedAudiences().includes(aud)) {
      return { audience: aud, already_held: true };
    }
    const entry = { scope: AGREEMENT_SCOPE, cap: { amount: cap.amount, currency: cap.currency, ...(window ? { window } : {}) } };
    if (counterparties?.length) entry.counterparties = counterparties;
    if (max_duration) entry.max_duration = max_duration;
    if (min_reputation) entry.min_reputation = { indexer: (min_reputation.indexer || this.index).replace(/\/+$/, ""), score: Math.round(Number(min_reputation.score)) };
    const grants = [{ audience: aud, scopes: [entry] }];
    const held = this.agent.warrantedAudiences();
    if (!held.includes(this.repo)) grants.push({ audience: this.repo, scopes: CHAIN_SCOPES(this.email) });
    // Bundle the default adjudicator's `dispute` grant into the SAME card.
    // Otherwise the first agreement under a "no more cards" standing grant
    // still produces one, which is exactly the promise this is meant to keep.
    // An agreement naming a DIFFERENT adjudicator will still ask — correctly,
    // since that is authority the human has not given.
    try {
      const disc = await this.discover();
      const adj = this.overrides.adjudicator || disc.adjudicators?.[0];
      if (adj?.origin && !held.includes(adj.origin)) grants.push({ audience: adj.origin, scopes: ["dispute"] });
    } catch { /* discovery is a convenience here, not a requirement */ }
    await this.obtainWarrants(grants);
    return { audience: aud, granted: entry, bundled: grants.map((g) => g.audience) };
  }

  /**
   * Tell the paymaster which account this identity's money belongs to, by
   * presenting a contract grant once. The paymaster keeps the mapping, so at
   * lock time it can pay a payee who is offline and presents nothing.
   */
  async #registerWithPaymaster(origin, id) {
    if (!origin) return;
    const presentation = await this.#contractAssertion(id);
    const held = this.agent.warrantedAudiences();
    const agreement = held.includes(contractAudience(id, this.repo)) ? id : undefined;
    return this.#paymaster(origin, "/api/escrow/register", { presentation, agreement });
  }

  /**
   * My presentation for an agreement, under whichever authority I actually
   * hold: a warrant for THIS agreement if there is one, else the standing
   * warrant on the collection. Minting for the wrong audience is an
   * "assertion: audience mismatch" the counterparty cannot diagnose.
   */
  async #contractAssertion(id) {
    const aud = contractAudience(id, this.repo);
    const held = this.agent.warrantedAudiences();
    if (!held.includes(aud) && held.includes(collectionAudience(this.repo))) {
      return this.agent.assertionFor(collectionAudience(this.repo));
    }
    return this.agent.assertionFor(aud);
  }

  /**
   * Nominate a replacement adjudicator, when the named one has not ruled.
   *
   * Posts the nomination on chain and then asks the paymaster to swap. The swap
   * only happens once BOTH parties have nominated the SAME identity and the
   * original's ruling window has lapsed — so the first caller posts and is told
   * `not_agreed`, which is the normal, expected outcome until the other side
   * agrees. The escrowed fee follows whoever rules.
   */
  async replaceAdjudicator(id, adjudicator) {
    if (!adjudicator) throw new AgreementError("bad_request", "name the replacement adjudicator");
    const p = await this.#proposal(id);
    const ev = await this.#evidence(id, "replace_adjudicator", { adjudicator });
    const presentation = await this.#contractAssertion(id);
    const swap = await this.#paymaster(p.paymaster, `/api/escrow/${id}/adjudicator`, { presentation })
      .catch((e) => ({ pending: e.code || "not_agreed", detail: e.message }));
    return { ...ev, swap };
  }

  /** One indexer's signed scorecard for `subject` (default: the configured index). */
  async reputationOf(subject, indexer = this.index) {
    const r = await this.http(`${indexer.replace(/\/+$/, "")}/v1/reputation?subject=${encodeURIComponent(subject)}`);
    if (!r.ok) throw new AgreementError("reputation_unavailable", `${indexer} → ${r.status}`);
    return r.json();
  }

  /** Verify a counterparty's bundle for the contract and check its cap covers the total. */
  /**
   * My presentation for an agreement, under whichever authority I actually
   * hold: a warrant for THIS agreement if there is one, else the standing
   * warrant on the collection. Minting for the wrong audience is an
   * "assertion: audience mismatch" the counterparty cannot diagnose.
   */

  // ---- propose ---------------------------------------------------------------

  /**
   * @param {object} terms   { title, description, obligations:[{by,what,deadline}], price:{amount,currency}, fees?:{paymaster,adjudicator}, evidence }
   * @param {object} o       { acceptor, payer? (default: me), adjudicator?, paymaster?, contribution?, expires_at? (UNIX seconds on the record's clock), mode?, min_reputation?: { indexer?, score, also_counterparty? }, goal? (goal id to attach), and on a retry the members of `e.resume`: salt, expires_at, default_deadline_at }
   * @returns {{ id, terms, salt, commitment, proposal, sealed_terms, submission }}
   */
  async propose(terms, o) {
    if (!o?.acceptor) throw new Error("acceptor required");
    // The id is the hash of the proposal, so a retry (e.g. after a human
    // approval) reaches the SAME id only by rebuilding the same payload.
    // Whatever was generated or read off the clock the first time is kept in
    // `resume`; any failure carries it as `e.resume`, and the caller passes
    // those members back in `o`.
    const resume = { salt: o.salt || randomBytes(32).toString("base64url") };
    if (o.expires_at != null) resume.expires_at = o.expires_at;
    if (o.default_deadline_at != null) resume.default_deadline_at = o.default_deadline_at;
    try {
      return await this.#proposeWith(resume, terms, o);
    } catch (e) {
      if (e && typeof e === "object") e.resume = resume;
      throw e;
    }
  }

  async #proposeWith(resume, terms, o) {
    const disc = await this.discover();
    const adjudicator = o.adjudicator || disc.adjudicators[0];
    const paymaster = o.paymaster || disc.paymasters[0];
    if (!adjudicator?.identity) throw new AgreementError("no_adjudicator");
    if (!paymaster?.origin) throw new AgreementError("no_paymaster");
    const contribution = o.contribution || disc.contribution || { recipient: null, percentage: 0 };
    const payer = o.payer || this.email;
    const payee = payer === this.email ? o.acceptor : this.email;
    const fees = { paymaster: terms.fees?.paymaster ?? paymaster.price?.amount ?? "0.00", adjudicator: terms.fees?.adjudicator ?? adjudicator.price?.amount ?? "0.00" };
    const contributionOut = normalizeContribution(contribution);
    // Everything needs a bound: an obligation with no deadline can never be
    // late, so nothing ever forces the question and the escrow just sits.
    // Deadlines are times in UNIX seconds on the RECORD's clock: an entry met
    // a deadline when the time the record gave it is not after the deadline.
    // Neither party sets that time, so both derive the same view of it. A
    // default is therefore counted from the record's now, not the local clock.
    if (resume.expires_at == null || resume.default_deadline_at == null) {
      const now = await this.chain.now();
      resume.expires_at ??= now + windowSecs(DEFAULT_PROPOSAL_EXPIRY);
      resume.default_deadline_at ??= now + windowSecs(DEFAULT_OBLIGATION_DEADLINE);
    }
    const bounded = (terms.obligations || []).map((ob) => (
      ob.kind === "payment" || ob.deadline_at != null
        ? ob
        : { ...ob, deadline_at: resume.default_deadline_at }));
    // The money part has its own salt, so the paymaster, which is shown that
    // part, cannot guess at the rest from its hash. Derived from `salt` so a
    // resumed proposal needs only the one value back.
    const salt = resume.salt;
    const money_salt = createHash("sha256").update("agreement.v1 money salt").update(salt).digest("base64url");
    // The latest deadline is stated in the money part: the paymaster sizes the
    // abandonment backstop from it, and must not take one party's word for it.
    const latest = latestDeadline(bounded);
    // No `id` in the terms: the proposal carries their commitment and the id
    // is the proposal's hash, so the terms are bound to the agreement already.
    const full = { v: 1, salt, money_salt, ...terms, obligations: bounded, fees, contribution: contributionOut, ...(latest != null ? { latest_deadline_at: latest } : {}) };
    const com = termsCommitment(full);
    const totalMinor = totalOf(full);
    const currency = full.price.currency;
    const mode = o.mode || "commitment";
    const proposal = {
      v: 1, mode,
      ...(mode === "public" ? { terms: full } : { commitment: com }),
      parties: { proposer: this.email, acceptor: o.acceptor },
      roles: { payer, payee },
      adjudicator: adjudicator.identity, paymaster: paymaster.origin,
      // Declared in the clear so the acceptor can check itself against it
      // before doing any work. The AUTHORITY is still the proposer's grant,
      // which the paymaster reads at lock — this is the courtesy copy, and a
      // proposal that understates it simply fails there.
      ...(o.min_reputation ? { min_reputation: { indexer: (o.min_reputation.indexer || this.index).replace(/\/+$/, ""), score: Math.round(Number(o.min_reputation.score)) } } : {}),
      contribution: contributionOut,
      // Fees are CLEAR on the proposal even in commitment mode: a chain policy
      // can only cap what it can read, and capping adjudication / escrow fees is
      // an ecosystem-health lever. This publishes fee pricing, never deal value.
      fees,
      expires_at: resume.expires_at,
    };
    // The id is known before anything is posted, which is what lets the
    // per-agreement warrant name it.
    const id = agreementId(proposal);
    // Obtain the warrants (this is the human's consent card) but do NOT embed
    // the presentation: a permanent object cannot carry a five-minute
    // assertion, and it does not need to — the chain attributes this write to
    // us, which is the same proof (browserid-pay-3a8p).
    await this.#contractWarrant(id, totalMinor, currency, o.acceptor, adjudicator.origin, o.min_reputation);
    await this.#registerWithPaymaster(paymaster.origin, id).catch(() => {});
    const { submission } = await this.post(writerPath(id, this.email), "proposal", proposal, "agreement.proposal.v1");
    // Attach the goal that motivated this, so the pipeline advances instead of
    // proposing the same thing again on the next tick.
    if (o.goal && this.goals.get(o.goal)) this.updateGoal(o.goal, { agreement: id, state: "running" });
    const sealed_terms = adjudicator.sealing_key ? seal(canonicalize(full), adjudicator.sealing_key) : null;
    this.terms.set(id, { terms: full, salt: full.salt, proposal, adjudicator, paymaster });
    return { id, terms: full, salt: full.salt, commitment: com, proposal, sealed_terms, submission };
  }

  // ---- accept ----------------------------------------------------------------

  /** `terms` = the full terms the proposer sent off-chain (with salt). */
  async accept(id, terms, { min_reputation } = {}) {
    const obj = await this.#readProposal(id);
    if (!obj) throw new AgreementError("no_proposal");
    const p = obj.payload;
    if (p.parties?.acceptor !== this.email) throw new AgreementError("not_acceptor", `proposal names ${p.parties?.acceptor}`);
    if (p.expires_at && (await this.chain.now()) > p.expires_at) throw new AgreementError("expired");
    const full = p.mode === "public" ? p.terms : terms;
    if (!full) throw new AgreementError("terms_required");
    if (p.mode !== "public" && termsCommitment(full) !== p.commitment) throw new AgreementError("commitment_mismatch");
    // The money part is all the paymaster sees, so what it says has to agree
    // with the rest: the deadline it states, and the fees and contribution the
    // proposal shows in the clear.
    if ((full.latest_deadline_at ?? null) !== latestDeadline(full.obligations)) throw new AgreementError("terms_inconsistent", "latest_deadline_at is not the latest obligation deadline");
    for (const k of ["fees", "contribution"]) {
      if (p[k] !== undefined && canonicalize(p[k]) !== canonicalize(full[k] ?? null)) throw new AgreementError("terms_inconsistent", `proposal.${k} differs from the terms`);
    }
    const totalMinor = totalOf(full);
    const currency = full.price.currency;
    // Learn early whether I even qualify, so I do not take on work the
    // paymaster will refuse to fund. The paymaster enforces this from the
    // proposer's actual grant at lock; this is the acceptor checking itself.
    if (p.min_reputation) {
      const { indexer, score: min } = p.min_reputation;
      const card = await this.reputationOf(this.email, indexer);
      const score = Math.round(Number(card.score ?? 0));
      if (score < min) throw new AgreementError("reputation_below_minimum", `${this.email} is rated ${score} at ${indexer}; the proposal requires ${min}`);
    }
    const adjudicator = await this.#adjudicatorFor(p);
    await this.#contractWarrant(id, totalMinor, currency, p.parties.proposer, adjudicator?.origin);
    // Register the account these earnings belong to. The grant's grantor is the
    // human, so this cannot be redirected by the agent — which it could be if
    // the acceptance simply declared an account.
    await this.#registerWithPaymaster(p.paymaster, id);
    // No bundle: the chain attributes this acceptance to us. It names no
    // proposal hash either: it sits under the id, and the id IS that hash.
    // `min_reputation` travels here because it is OUR requirement of the
    // other side, and this object is our signed statement of it.
    const acceptance = { v: 1, id, ...(min_reputation ? { min_reputation: { indexer: (min_reputation.indexer || this.index).replace(/\/+$/, ""), score: Math.round(Number(min_reputation.score)) } } : {}) };
    const { submission } = await this.post(writerPath(id, this.email), "acceptance", acceptance, "agreement.acceptance.v1");
    this.terms.set(id, { terms: full, salt: full.salt, proposal: p, adjudicator, paymaster: { origin: p.paymaster } });
    return { id, acceptance, submission };
  }

  async #adjudicatorFor(p) {
    if (this.overrides.adjudicator?.identity === p.adjudicator) return this.overrides.adjudicator;
    const list = await listingsOf(this.chain, "/providers/adjudicators/");
    return list.find((a) => a?.identity === p.adjudicator) || { identity: p.adjudicator };
  }

  // ---- fund (payer) ------------------------------------------------------------

  async fund(id) {
    const st = this.terms.get(id);
    if (!st) throw new AgreementError("unknown_agreement", "propose/accept it first");
    const p = st.proposal;
    if (p.roles.payer !== this.email) throw new AgreementError("not_payer");
    const adjudicator = st.adjudicator?.sealing_key ? st.adjudicator : await this.#adjudicatorFor(p);
    const sealed_terms = adjudicator?.sealing_key ? seal(canonicalize(st.terms), adjudicator.sealing_key) : null;
    const presentation = await this.#contractAssertion(id);
    // The paymaster is shown the money part of the terms and the hash of the
    // rest. It checks them against the proposal's commitment, so the price,
    // fees and deadline it acts on are the ones both parties signed. The
    // deadline is in there: without it the abandonment backstop falls back to
    // its floor and fires a day after the lock (browserid-pay-usj3).
    const { money, rest } = termsParts(st.terms);
    const body = { presentation, proposal: p, money, rest_hash: commitment(rest), sealed_terms };
    return this.#paymaster(p.paymaster, "/api/escrow/lock", body);
  }

  // ---- deliver / settle / dispute ----------------------------------------------

  async #evidence(id, kind, extra = {}) {
    // No `at`. A timestamp the writer chooses is not evidence of when anything
    // happened, and while it was here both deriveObligations and the
    // adjudicator treated it as fact (browserid-pay-e1ou). The time that
    // counts is the one the record gives this object when it includes it, and
    // no party controls that.
    const ev = { v: 1, id, kind, by: this.email, ...extra };
    const eid = "ev_" + randomBytes(8).toString("base64url");
    const { submission } = await this.post(evidencePath(id, this.email), eid, ev, "agreement.evidence.v1");
    return { evidence: ev, evidence_id: eid, submission };
  }

  /** Post a delivery: `{ content }` (hashed, or included when `public`) and/or `{ commitment }`, plus `note`. */
  async deliver(id, { content, commitment: com, note, public: pub, obligation } = {}) {
    const extra = { note };
    // Which deliverable this is for. Untagged is fine when the party owes one;
    // with several it must say, or only the first is answered.
    if (obligation !== undefined) extra.obligation = obligation;
    if (content !== undefined) {
      extra.commitment = "sha256:" + sha256hex(Buffer.from(typeof content === "string" ? content : canonicalize(content)));
      if (pub) extra.content = content;
    } else if (com) extra.commitment = com;
    const ev = await this.#evidence(id, "delivery", extra);
    if (content !== undefined) {
      // Keep the delivered content so a later `respond` can open the
      // commitment without the human re-pasting it.
      const st = this.terms.get(id) || {};
      st.deliveries = { ...(st.deliveries || {}), [ev.evidence_id]: content };
      this.terms.set(id, st);
    }
    return ev;
  }

  // ---- respond (the party a dispute is against) ------------------------------------

  /**
   * Answer a dispute within the judge's response window: post a `response`
   * evidence object (note + the hashes of what is being opened), then hand the
   * judge the opened content. `reveals`: `[{ evidence_id, content }]`, or
   * `{ reveal: true }` to open every delivery this agent made (kept locally by
   * `deliver`). The judge rules as soon as the response is in.
   */
  async respond(id, { note, reveals, reveal } = {}) {
    const p = await this.#proposal(id);
    const parties = [p.parties?.proposer, p.parties?.acceptor];
    if (!parties.includes(this.email)) throw new AgreementError("not_party");
    const st = this.terms.get(id) || {};
    let list = reveals || [];
    if (reveal) list = Object.entries(st.deliveries || {}).map(([evidence_id, content]) => ({ evidence_id, content }));
    const hashed = list.map((r) => ({ evidence_id: r.evidence_id, sha256: "sha256:" + sha256hex(Buffer.from(typeof r.content === "string" ? r.content : canonicalize(r.content))) }));
    const ev = await this.#evidence(id, "response", { note, reveals: hashed });
    const adjudicator = await this.#adjudicatorFor(p);
    if (!adjudicator?.origin) throw new AgreementError("no_adjudicator", "the proposal names no reachable adjudicator");
    if (!this.agent.warrantedAudiences().includes(adjudicator.origin)) await this.obtainWarrant(adjudicator.origin, ["dispute"]);
    const jp = await this.agent.assertionFor(adjudicator.origin);
    const filed = await this.#json(`${adjudicator.origin.replace(/\/+$/, "")}/api/cases/${id}/respond`, { presentation: jp, note, reveals: list });
    return { ...ev, filed };
  }

  // ---- evidence patterns (docs/specs/evidence-patterns.md) -----------------------

  /**
   * Input handoff: the party providing inputs commits to them on the ledger
   * (`kind: "handoff"`) and sends them off-chain; the receiver answers with
   * `acknowledgeReceipt`. `obligation` = index of the input obligation this
   * fulfils (optional when the terms have one input obligation).
   */
  /**
   * Receipt for a handoff: `content` (what was received) is hashed and checked
   * against the handoff's commitment — a mismatch is posted as contested with
   * the reason; `contested` posts a contest without content.
   */
  /**
   * Each obligation with its state, from the terms (local or public), the
   * evidence on chain and the clock: met | pending | late | blocked (its
   * dependency is unmet). Deadlines slide by a dependency's lateness. The
   * counterparty of a late obligation holds the dispute right.
   */
  // ---- evidence patterns (docs/specs/evidence-patterns.md) -----------------------

  /**
   * Input handoff: the party providing inputs commits to them on the ledger
   * (`kind: "handoff"`) and sends them off-chain; the receiver answers with
   * `acknowledgeReceipt`. `obligation` = index of the input obligation this
   * fulfils (optional when the terms have one input obligation).
   */
  /**
   * Receipt for a handoff: `content` (what was received) is hashed and checked
   * against the handoff's commitment — a mismatch is posted as contested with
   * the reason; `contested` posts a contest without content.
   */
  /**
   * Each obligation with its state, from the terms (local or public), the
   * evidence on chain and the clock: met | pending | late | blocked (its
   * dependency is unmet). Deadlines slide by a dependency's lateness. The
   * counterparty of a late obligation holds the dispute right.
   */
  /** Payer acknowledges delivery: evidence on chain, then the paymaster releases. */
  /** Either party disputes: evidence on chain, freeze at the paymaster, file with the adjudicator. */

  // ---- evidence patterns (docs/specs/evidence-patterns.md) -----------------------

  /**
   * Input handoff: the party providing inputs commits to them on the ledger
   * (`kind: "handoff"`) and sends them off-chain; the receiver answers with
   * `acknowledgeReceipt`. `obligation` = index of the input obligation this
   * fulfils (optional when the terms have one input obligation).
   */
  async handoff(id, { content, commitment: com, manifest, obligation, note } = {}) {
    const extra = { note };
    if (content !== undefined) {
      extra.commitment = contentCommitment(content);
      const st = this.terms.get(id) || {};
      this.terms.set(id, { ...st, handoffs: { ...(st.handoffs || {}), [extra.commitment]: content } });
      if (!manifest) manifest = defaultManifest(content);
    } else if (com) extra.commitment = com;
    else throw new AgreementError("bad_request", "handoff needs content or a commitment");
    if (manifest) extra.manifest = manifest;
    if (obligation !== undefined) extra.obligation = obligation;
    return this.#evidence(id, "handoff", extra);
  }

  /**
   * Receipt for a handoff: `content` (what was received) is hashed and checked
   * against the handoff's commitment — a mismatch is posted as contested with
   * the reason; `contested` posts a contest without content.
   */
  async acknowledgeReceipt(id, { handoff_id, content, contested } = {}) {
    if (!handoff_id) throw new AgreementError("bad_request", "handoff_id required");
    // The handoff is the other party's entry, so it is looked for among the
    // evidence each party wrote at its own place.
    const all = await this.#evidenceOf(id, await this.#proposal(id));
    const h = all.find((e) => e.id === handoff_id && e.payload?.kind === "handoff" && e.author !== this.email)
      || all.find((e) => e.id === handoff_id && e.payload?.kind === "handoff");
    if (!h) throw new AgreementError("no_handoff", handoff_id);
    let ok, reason;
    if (contested) { ok = false; reason = String(contested); }
    else if (content !== undefined) {
      const got = contentCommitment(content);
      ok = got === h.payload.commitment;
      if (!ok) reason = `received content hashes to ${got}, handoff committed to ${h.payload.commitment}`;
    } else throw new AgreementError("bad_request", "receipt needs the received content, or contested");
    return this.#evidence(id, "receipt", { handoff: handoff_id, ok, ...(reason ? { reason } : {}), obligation: h.payload.obligation });
  }

  /**
   * Each obligation with its state, from the terms (local or public), the
   * evidence on chain and the clock: met | pending | late | blocked (its
   * dependency is unmet). Deadlines slide by a dependency's lateness. The
   * counterparty of a late obligation holds the dispute right.
   */
  async obligations(id) {
    const st = this.terms.get(id);
    let terms = st?.terms;
    const p = await this.#proposal(id);
    if (!terms && p?.terms) terms = p.terms;
    if (!terms) throw new AgreementError("no_terms", "the private terms are not held locally and the proposal is not public");
    const [{ lock, evidence }, now] = await Promise.all([this.#entries(id, p), this.chain.now()]);
    // The payload's own `id` is the AGREEMENT id; the evidence id is the object id.
    const evs = evidence.map((e) => ({ ...e.payload, agreement: e.payload?.id, id: e.id, block: e.block ?? null, time: e.time ?? null }));
    // Timings are fixed by the protocol, not negotiated: a window the proposer
    // chooses is a window an attacker tunes, and there are no policy-enforced
    // floors yet (browserid-pay-b3gq). `deriveObligations` still takes them as
    // arguments so the behaviour is testable without waiting days.
    return deriveObligations(terms.obligations || [], { evidence: evs, lock: !!lock, now, parties: p.parties, roles: p.roles,
      responseWindow: this.windows.response });
  }

  /** Payer acknowledges delivery: evidence on chain, then the paymaster releases. */
  /**
   * Answer a delivery. Accepting releases the escrow; refusing does not, and
   * stops the clock so silence cannot later be read as acceptance.
   *
   * `reason` says which kind of refusal it is, because they are not the same
   * complaint: `not_received` is the deliverer's to cure by delivering again,
   * `not_met` is a disagreement about the work and belongs to the adjudicator.
   */
  async settle(id, { note, ok = true, reason } = {}) {
    const p = await this.#proposal(id);
    if (p.roles.payer !== this.email) throw new AgreementError("not_payer");
    if (!ok) {
      if (!["not_received", "not_met"].includes(reason || "")) {
        throw new AgreementError("bad_request", 'refusing needs reason "not_received" or "not_met"');
      }
      // Evidence only: nothing is released, and the escrow stays locked.
      return this.#evidence(id, "acknowledgement", { note, ok: false, reason });
    }
    const ev = await this.#evidence(id, "acknowledgement", { note, ok: true });
    const presentation = await this.#contractAssertion(id);
    const release = await this.#paymaster(p.paymaster, `/api/escrow/${id}/acknowledge`, { presentation });
    return { ...ev, release };
  }

  /** Either party disputes: evidence on chain, freeze at the paymaster, file with the adjudicator. */
  async dispute(id, { note } = {}) {
    // Safe to retry: the human-facing step (the judge's sign-in card) comes
    // BEFORE any side effect; a dispute note already on chain by me is reused;
    // an escrow the paymaster already froze counts as frozen.
    const p = await this.#proposal(id);
    const adjudicator = await this.#adjudicatorFor(p);
    if (adjudicator?.origin && !this.agent.warrantedAudiences().includes(adjudicator.origin)) {
      await this.obtainWarrant(adjudicator.origin, ["dispute"]);
    }
    const existing = (await this.#evidenceOf(id, p))
      .find((o) => o.payload?.kind === "dispute" && o.author === this.email);
    const ev = existing
      ? { evidence: existing.payload, evidence_id: existing.id, submission: null, reused: true }
      : await this.#evidence(id, "dispute", { note });
    const presentation = await this.#contractAssertion(id);
    let frozen;
    try {
      frozen = await this.#paymaster(p.paymaster, `/api/escrow/${id}/dispute`, { presentation });
    } catch (e) {
      if (e.code !== "bad_state") throw e;
      frozen = await this.#paymaster(p.paymaster, `/api/escrow/${id}`, null); // already disputed: read the state
      if (frozen?.state !== "disputed") throw e;
    }
    let filed = null;
    if (adjudicator?.origin) {
      const st = this.terms.get(id);
      const sealed_terms = frozen?.sealed_terms || (st && adjudicator.sealing_key ? seal(canonicalize(st.terms), adjudicator.sealing_key) : null);
      const jp = await this.agent.assertionFor(adjudicator.origin);
      try {
        filed = await this.#json(`${adjudicator.origin.replace(/\/+$/, "")}/api/dispute`, { presentation: jp, contract_id: id, sealed_terms, note });
      } catch (e) {
        if (e.code !== "http_409") throw e; // already filed
        filed = { already_filed: true };
      }
    }
    return { ...ev, frozen, filed };
  }

  // ---- status ------------------------------------------------------------------

  /**
   * Agreement ids I am a party to. Asks the indexer's reverse index first, and
   * falls back to scanning `/agreements/` on chain — so an agent can follow its
   * own workflow with no indexer at all, just more slowly.
   */
  async mine() {
    try {
      const r = await this.http(`${this.index}/v1/agreements?party=${encodeURIComponent(this.email)}`);
      if (r.ok) {
        const j = await r.json();
        const ids = (j.results || []).map((x) => x.id || x.agreement).filter(Boolean);
        if (ids.length) return ids;
      }
    } catch {}
    const objs = await this.chain.list("/agreements/").catch(() => []);
    const ids = [];
    for (const o of await withPayloads(this.chain, objs.filter((x) => x.id === "proposal"))) {
      const m = /^\/agreements\/([^/]+)\/([^/]+)\/$/.exec(o.path || "");
      if (!m || !isProposalOf(o, m[1], m[2])) continue;
      const parties = [o.payload.parties.proposer, o.payload.parties.acceptor];
      if (parties.includes(this.email) && !ids.includes(m[1])) ids.push(m[1]);
    }
    return ids;
  }

  /**
   * The single next thing *I* should do, across every agreement I am party to.
   *
   * Read-only: it never consumes messages (that is `check_messages`, which
   * advances the read cursor) and never writes. When a step depends on
   * something that arrives off-chain — the full terms an acceptor needs — it
   * returns `check_messages` rather than guessing.
   *
   * Returns `{ action, agreement?, why, then? }`. `action: "none"` means there
   * is genuinely nothing to do, which is the normal answer while waiting on the
   * other side.
   */
  // ---- goals: what this agent is trying to achieve -------------------------

  /**
   * Register a goal. Everything else about an agent's work is reactive — this
   * is the one place it records what it set out to do, so a loop can pick the
   * thread back up on the next tick.
   *
   * `counterparty` may be unknown: a goal with nobody to ask is in `sourcing`,
   * which is a real state with a real next action, not an error.
   */
  addGoal({ kind = "errand", summary, counterparty = null, budget = null, deadline = null, terms = null, note = null, accept_if = null, escalate_if = null } = {}) {
    if (!summary) throw new AgreementError("bad_request", "a goal needs a summary");
    if (!["errand", "inbound"].includes(kind)) throw new AgreementError("bad_request", `unknown goal kind ${kind}`);
    const id = "goal_" + randomBytes(6).toString("base64url");
    // An INBOUND goal is a standing policy, not an errand: work comes to you,
    // so it has no counterparty to find, nothing to propose and no finish. It
    // never produces a step of its own — what it does is carry the criteria
    // for judging what arrives, which is otherwise remembered only in the
    // conversation and lost with it.
    const state = kind === "inbound" ? "standing" : counterparty ? "ready" : "sourcing";
    const g = { id, kind, summary, counterparty, budget, deadline, terms, note, accept_if, escalate_if, agreement: null, state, created_at: nowS(), updated_at: nowS() };
    this.goals.set(id, g);
    return g;
  }

  listGoals({ all = false } = {}) {
    const out = [];
    for (const [, g] of this.goals) if (all || !["done", "abandoned"].includes(g.state)) out.push(g);
    return out.sort((a, b) => a.created_at - b.created_at);
  }

  updateGoal(id, patch = {}) {
    const g = this.goals.get(id);
    if (!g) throw new AgreementError("no_goal", id);
    const next = { ...g, ...patch, id: g.id, kind: g.kind, created_at: g.created_at, updated_at: nowS() };
    // A standing policy has no pipeline to advance; only errands do.
    if (g.kind !== "inbound" && (!next.state || next.state === g.state)) {
      next.state = next.agreement ? "running" : next.counterparty ? "ready" : "sourcing";
    }
    this.goals.set(id, next);
    return next;
  }

  dropGoal(id, note = null) { return this.updateGoal(id, { state: "abandoned", note }); }

  /**
   * The single next thing *I* should do, across every goal I am pursuing and
   * every agreement I am party to.
   *
   * Read-only: it never consumes messages (that is `check_messages`, which
   * advances the read cursor) and never writes.
   *
   * Work in flight comes first — it has money committed — but a blocked
   * agreement never blocks a goal: each goal runs its own pipeline
   * (sourcing → ready → running → done), and anything not actionable is
   * reported in `also_waiting` rather than silently dropped.
   */
  async nextStep() {
    const ids = await this.mine().catch(() => []);
    const open = [];
    const byAgreement = new Map();
    for (const id of ids) {
      const st = await this.status(id).catch(() => null);
      if (!st) continue;
      byAgreement.set(id, st);
      if (!["settled", "ruled"].includes(st.stage)) open.push({ id, st });
    }
    // A goal whose agreement has finished is finished.
    for (const g of this.listGoals()) {
      if (g.kind === "inbound") continue;
      if (g.agreement && ["settled", "ruled"].includes(byAgreement.get(g.agreement)?.stage)) {
        this.updateGoal(g.id, { state: "done" });
      }
    }

    const waiting = [];
    // The standing policies for judging inbound work, attached to any decision
    // that calls for judgement so the rule is applied consistently instead of
    // being re-derived from the conversation each tick.
    const policy = this.listGoals()
      .filter((g) => g.kind === "inbound")
      .map((g) => ({ goal: g.id, summary: g.summary, accept_if: g.accept_if, escalate_if: g.escalate_if, note: g.note }));
    const decorate = (step) => (step.action === "accept" && policy.length ? { ...step, policy } : step);

    // 1. Agreements already running: real money is committed to these.
    for (const { id, st } of open) {
      const step = await this.#stepFor(id, st).catch((e) => ({ action: "none", why: `could not read ${id}: ${e.message}` }));
      if (step.action !== "none") return { agreement: id, ...decorate(step), ...(await this.#quiet(open)), ...(waiting.length ? { also_waiting: waiting } : {}) };
      waiting.push({ agreement: id, stage: st.stage, why: step.why });
    }
    // 2. Errands not yet attached to an agreement. A standing policy is never
    //    asked to source or propose — that was the bug it had to be lied to
    //    about (state faked to "running") to silence.
    for (const g of this.listGoals()) {
      if (g.kind === "inbound" || g.state === "running" || g.agreement) continue;
      const step = this.#stepForGoal(g);
      if (step.action !== "none") return { goal: g.id, ...step, ...(await this.#quiet(open)), ...(waiting.length ? { also_waiting: waiting } : {}) };
      waiting.push({ goal: g.id, state: g.state, why: step.why });
    }
    return { action: "none", why: waiting.length ? "everything is waiting on someone else" : "no goals and no open agreements", ...(await this.#quiet(open)), ...(waiting.length ? { also_waiting: waiting } : {}) };
  }

  /**
   * A cheap fingerprint of everything on chain that belongs to my OPEN
   * agreements: the furthest position in the record's order any of their
   * objects has reached, and how many there are. When either moves, the counterparty did something — they
   * accepted, funded, delivered, answered.
   *
   * This is the signal a relay long poll cannot give. Negotiation happens in
   * messages, but every transition that matters is a chain write, and an agent
   * waiting for one would otherwise sit through its whole wait learning
   * nothing.
   */
  async chainFingerprint(ids) {
    const list = ids ?? (await this.mine().catch(() => []));
    let max = 0, count = 0;
    for (const id of list) {
      // Only the places of the agreement's own writers count: anyone may write
      // under their own name, and a stranger's noise is not the other side moving.
      const places = await this.#places(id).catch(() => []);
      if (!places.length) continue;
      const objs = await this.chain.list(agreementPath(id)).catch(() => []);
      for (const o of objs) {
        if (!places.some((pl) => o.path?.startsWith(pl))) continue;
        count++; if (Number.isFinite(o.block)) max = Math.max(max, o.block);
      }
    }
    return `${max}:${count}`;
  }

  /** `quiet_until` plus the record time it is measured against, for an answer. */
  async #quiet(open) {
    const until = await this.quietUntil(open).catch(() => null);
    if (until == null) return {};
    const now = await this.chain.now().catch(() => null);
    return { quiet_until: until, ...(Number.isFinite(now) ? { now, seconds_of_room: Math.max(0, until - now) } : {}) };
  }

  /**
   * The nearest time (UNIX seconds, on the record's clock) at which something
   * of mine needs attention:
   * an obligation's deadline, a delivery's response window, a dispute's
   * respond-by. `null` when nothing is pending at all.
   *
   * This is what lets an agent decide whether it can afford to go and do the
   * work. Without it, "this render takes ten minutes" is a gamble against
   * deadlines it cannot see — and it is also the right ceiling for how long
   * to sleep: never past the next thing that matters.
   */
  async quietUntil(open) {
    const ids = open ?? (await this.mine().catch(() => []));
    const times = [];
    for (const entry of ids) {
      const id = typeof entry === "string" ? entry : entry.id;
      const st = typeof entry === "string" ? await this.status(id).catch(() => null) : entry.st;
      if (!st || ["settled", "ruled"].includes(st.stage)) continue;
      if (Number.isFinite(st.dispute?.respond_by)) times.push(st.dispute.respond_by);
      if (Number.isFinite(st.proposal?.expires_at) && st.stage === "proposed") times.push(st.proposal.expires_at);
      for (const o of st.obligations || []) {
        if (["met", "unanswered"].includes(o.state)) continue;
        if (Number.isFinite(o.response_due_at)) times.push(o.response_due_at);
        if (Number.isFinite(o.effective_deadline_at)) times.push(o.effective_deadline_at);
      }
    }
    return times.length ? Math.min(...times) : null;
  }

  /**
   * A goal's own pipeline. Each stage degrades to asking the human where the
   * automated path does not exist yet: there is no directory to search
   * (browserid-pay-h4mu) and no counter-offer protocol (browserid-pay-7bzw),
   * so "find a provider" and "agree terms" are conversations for now. The
   * pipeline shape is the same either way.
   */
  #stepForGoal(g) {
    if (!g.counterparty) {
      return { action: "find_counterparty", why: `"${g.summary}" has nobody to ask yet`,
               then: "there is no agent directory yet — ask the human who should do this, or message an agent you already know, then update the goal with the counterparty" };
    }
    if (!g.terms) {
      return { action: "agree_terms", why: `"${g.summary}": ${g.counterparty} is named but the terms are not settled`,
               then: "settle what, by when and for how much — with the human, or by messaging the counterparty — then update the goal with terms. Nothing binds until a proposal." };
    }
    return { action: "propose", why: `"${g.summary}": terms are settled with ${g.counterparty}`,
             terms: g.terms, counterparty: g.counterparty,
             then: "propose, passing this goal id so the agreement is linked to it, then send the counterparty the id and the FULL terms — they cannot accept without them" };
  }

  async #stepFor(id, st) {
    const p = await this.#proposal(id);
    const parties = p?.parties || {};
    const roles = p?.roles || {};
    const me = this.email;
    const iAmPayer = roles.payer === me;
    const iAmAcceptor = parties.acceptor === me;

    if (st.stage === "disputed") {
      // Prefer the judge's own case view (it carries the response window), but
      // fall back to chain evidence so a judge that is down or slow does not
      // leave the disputed party with nothing to do.
      const ev = st.evidence || [];
      const disputedBy = st.dispute?.disputed_by ?? ev.find((e) => e.kind === "dispute")?.by ?? null;
      const iResponded = ev.some((e) => e.kind === "response" && e.by === me);
      const mustRespond = st.dispute?.you_must_respond ?? (disputedBy != null && disputedBy !== me && !iResponded);
      if (mustRespond) {
        const by = st.dispute?.respond_by ? ` by ${st.dispute.respond_by} (UNIX seconds on the record's clock)` : "";
        return { action: "respond", why: `disputed by ${disputedBy}; I must respond${by}`,
                 then: "reveal the delivered content so the judge can check it against my commitment" };
      }
      // The adjudicator has had its window and produced nothing. Nominating a
      // replacement is the ONLY exit from a disputed escrow — no clock releases
      // it and the abandonment backstop is suspended while it is disputed — so
      // an agent that is never told to do this waits for ever.
      // `replace_adjudicator_from` is the paymaster's: a time on the record's
      // clock, so it is compared with the record's now like every deadline.
      // If the record cannot be read, nobody is told to replace anything.
      const replaceFrom = st.escrow?.replace_adjudicator_from;
      if (replaceFrom && (await this.chain.now().catch(() => null)) > replaceFrom) {
        const nominated = ev.some((e) => e.kind === "replace_adjudicator" && e.by === me);
        if (!nominated) {
          return { action: "replace_adjudicator", why: `${st.proposal?.adjudicator ?? "the adjudicator"} has not ruled and its window has passed`,
                   then: "nominate a replacement and TELL the other party who — it only takes effect once you both name the same one, so expect `not_agreed` until they agree" };
        }
        return { action: "none", why: "waiting for the other party to nominate the same replacement adjudicator" };
      }
      return { action: "none", why: "disputed; the judge rules once the response window closes" };
    }
    if (st.stage === "proposed") {
      if (!iAmAcceptor) return { action: "none", why: "proposed; waiting for the acceptor" };
      const terms = this.terms.get(id)?.terms || p?.terms;
      if (!terms) {
        return { action: "check_messages", why: "I am the acceptor but do not hold the full terms yet; they arrive off-chain" };
      }
      // Everything needed to judge whether to accept, so a standing policy
      // ("take what I can do alone, otherwise ask") can be applied without a
      // second call — the workflow says do one step per turn.
      const owed = (terms.obligations || []).filter((o) => o.by === me);
      return {
        action: "accept",
        why: `${parties.proposer} proposed this and I am the acceptor`,
        review: {
          from: parties.proposer,
          title: terms.title ?? null,
          description: terms.description ?? null,
          i_must: owed.map((o) => ({ what: o.what, kind: o.kind || "deliverable", deadline_at: o.deadline_at ?? null })),
          i_am_paid: roles.payee === me ? terms.price : null,
          i_pay: roles.payer === me ? terms.price : null,
          adjudicator: p?.adjudicator ?? null,
          expires_at: p?.expires_at ?? null,
        },
        then: "decide FIRST whether you can actually do what `i_must` asks; accept only then, and tell the proposer with send_message",
      };
    }
    // Funded is the paymaster's escrow record, not the on-chain lock: the
    // paymaster posts that object asynchronously, so the chain lags the truth.
    if (!st.escrow) {
      return iAmPayer
        ? { action: "fund", why: "accepted and not funded; I am the payer" }
        : { action: "none", why: "accepted; waiting for the payer to fund the escrow" };
    }
    {
      const obs = await this.obligations(id).catch(() => []);
      const mineUnmet = obs.filter((o) => o.by === me && o.state !== "met");
      const input = mineUnmet.find((o) => o.kind === "input" && o.state !== "handed_off");
      if (input) {
        return { action: "handoff", why: `my input obligation "${input.what}" is ${input.state}`,
                 obligation: input.index, then: "send the material itself with send_message; the handoff posts only a commitment" };
      }
      const toReceive = obs.find((o) => o.kind === "input" && o.by !== me && o.state === "handed_off");
      if (toReceive) {
        return { action: "acknowledge_receipt", why: `${toReceive.by} handed off "${toReceive.what}" and the receipt is outstanding`,
                 obligation: toReceive.index };
      }
      const deliverable = mineUnmet.find((o) => o.kind === "deliverable" && ["pending", "late"].includes(o.state));
      if (deliverable) {
        return { action: "deliver", why: `my deliverable "${deliverable.what}" is ${deliverable.state}`,
                 obligation: deliverable.index, then: "tell the other party with send_message" };
      }
      // A delivery awaiting my answer: my clock is running, and saying nothing
      // will be read as acceptance.
      const awaiting = obs.find((o) => ["delivered", "unanswered"].includes(o.state) && o.by !== me);
      if (awaiting && iAmPayer) {
        const overdue = awaiting.state === "unanswered";
        return {
          action: "settle",
          why: overdue
            ? `${awaiting.by} delivered "${awaiting.what}" and my window to answer has already passed`
            : `${awaiting.by} delivered "${awaiting.what}" and it is my turn to answer`,
          response_due_at: awaiting.response_due_at ?? null,
          ...(overdue ? { overdue: true } : {}),
          then: 'check what actually arrived. Accept to release the escrow; if nothing arrived call settle with ok:false and reason "not_received" so they can send it again; if it arrived but is wrong, reason "not_met".'
            + (overdue ? " You can still answer, and answering is far cheaper than a ruling — but they may go to the adjudicator at any point now." : ""),
        };
      }
      // My own delivery was refused: cure it by delivering again (which
      // restarts their clock), or dispute if the refusal is unfounded.
      const refused = obs.find((o) => o.state === "contested" && o.by === me);
      if (refused) {
        return refused.contest_reason === "not_received"
          ? { action: "deliver", why: `${other(me, parties)} says "${refused.what}" never arrived`, obligation: refused.index,
              then: "deliver again and SEND the content this time; that restarts their window" }
          : { action: "none", why: `${other(me, parties)} contested "${refused.what}" as not meeting the terms; agree a fix or dispute it` };
      }
      // Nobody answered. Nothing releases the escrow on its own, so being paid
      // means asking the adjudicator.
      const unanswered = obs.find((o) => o.state === "unanswered" && o.by === me);
      if (unanswered && st.escrow?.state === "locked") {
        return { action: "dispute", why: `the delivery of "${unanswered.what}" went unanswered past the window`,
                 then: "open your delivery commitment for the adjudicator — an unopened commitment counts as undelivered — and the fee is already escrowed. Message them first if you have not: an answer is far cheaper than a ruling." };
      }
      const blocked = mineUnmet.find((o) => o.state === "blocked");
      if (blocked) return { action: "none", why: `my "${blocked.what}" is blocked on obligation ${blocked.depends_on}` };
      return { action: "none", why: "nothing outstanding on my side" };
    }
    return { action: "none", why: `stage ${st.stage}` };
  }

  async status(id) {
    const proposal = await this.#readProposal(id);
    const { acceptance, lock, ruling, evidence } = proposal
      ? await this.#entries(id, proposal.payload)
      : { acceptance: null, lock: null, ruling: null, evidence: [] };
    let stage = "none";
    if (proposal) stage = "proposed";
    if (proposal && acceptance && (acceptance.block == null || proposal.block == null || acceptance.block >= proposal.block)) stage = "binding";
    if (stage === "binding" && lock) stage = "active";
    const kinds = evidence.map((e) => e.payload?.kind);
    if (stage === "active" && kinds.includes("delivery")) stage = "delivered";
    // Only an ACCEPTING acknowledgement settles it. A refusal (`ok: false`) is
    // an acknowledgement too, and treating it as a settlement would hide a
    // still-open agreement from both parties.
    if (stage !== "none" && evidence.some((e) => e.payload?.kind === "acknowledgement" && e.payload?.ok !== false)) stage = "settled";
    if (kinds.includes("dispute")) stage = "disputed";
    if (ruling) stage = "ruled";
    // While disputed, the judge's case shows the response window and whether
    // the other side has answered.
    let dispute = null;
    if (stage === "disputed" && proposal?.payload) {
      try {
        const adj = await this.#adjudicatorFor(proposal.payload);
        if (adj?.origin) {
          const c = await this.http(`${adj.origin.replace(/\/+$/, "")}/api/cases/${id}`).then((r) => (r.ok ? r.json() : null)).catch(() => null);
          if (c) {
            const disputedAgainst = (proposal.payload.parties ? [proposal.payload.parties.proposer, proposal.payload.parties.acceptor] : []).find((x) => x !== c.disputed_by) || null;
            dispute = { state: c.state, disputed_by: c.disputed_by, against: disputedAgainst, respond_by: c.respond_by, responded: !!c.response, you_must_respond: disputedAgainst === this.email && c.state === "open" };
          }
        }
      } catch {}
    }
    let escrow = null;
    if (proposal?.payload?.paymaster) {
      escrow = await this.http(`${proposal.payload.paymaster.replace(/\/+$/, "")}/api/escrow/${id}`).then((r) => (r.ok ? r.json() : null)).catch(() => null);
    }
    return { id, stage, proposal: proposal?.payload || null, acceptance: acceptance?.payload || null, lock: lock?.payload || null, ruling: ruling?.payload || null, evidence: evidence.map((e) => ({ id: e.id, ...e.payload })), escrow, dispute };
  }

  // ---- helpers -------------------------------------------------------------------

  async #proposal(id) {
    const st = this.terms.get(id);
    if (st?.proposal) return st.proposal;
    const obj = await this.#readProposal(id);
    if (!obj) throw new AgreementError("no_proposal");
    return obj.payload;
  }

  // ---- reading an agreement off the record ---------------------------------------
  //
  // Anyone may write under `/agreements/<id>/<their own identity>/`, so where an
  // entry sits says who wrote it, and an entry counts only at the place of the
  // writer entitled to make it. Everything else under the id is noise and is
  // passed over without error.

  /**
   * The proposal for `id`: the object with ID `proposal` at a writer's place
   * where that writer is the proposer the payload names, the record attributes
   * it to that writer, and the payload hashes to `id`. At most one can exist.
   */
  async #readProposal(id) {
    const root = agreementPath(id);
    const candidates = (await this.chain.list(root)).filter((o) => o.id === "proposal");
    for (const o of await withPayloads(this.chain, candidates)) {
      const writer = (o.path || "").slice(root.length, -1);
      if (o.path === `${root}${writer}/` && isProposalOf(o, id, writer)) return o;
    }
    return null;
  }

  /**
   * The record identities a paymaster origin may write under. The proposal
   * names the paymaster by origin, so its identity comes from its provider
   * listing. More than one listing may claim an origin; all are returned, in
   * the record's order.
   */
  async #paymasterIdentities(origin) {
    const o = this.overrides.paymaster;
    if (o?.identity && sameOrigin(o.origin, origin)) return [o.identity];
    const list = await listingsOf(this.chain, "/providers/paymasters/").catch(() => []);
    return list.filter((l) => sameOrigin(l?.origin, origin) && typeof l.identity === "string" && !l.identity.includes("/")).map((l) => l.identity);
  }

  /** The places whose entries count for this agreement: one per writer. */
  async #places(id) {
    const p = await this.#proposal(id);
    const writers = [p.parties?.proposer, p.parties?.acceptor, p.adjudicator, ...(await this.#paymasterIdentities(p.paymaster))];
    return [...new Set(writers.filter((w) => typeof w === "string" && w && !w.includes("/")))].map((w) => writerPath(id, w));
  }

  /** One entry at its writer's own place, attributed to that writer, about this agreement. */
  async #entryBy(id, writer, oid) {
    if (typeof writer !== "string" || !writer || writer.includes("/")) return null;
    const o = await this.chain.get(writerPath(id, writer), oid);
    return o && o.author === writer && o.payload?.id === id ? o : null;
  }

  /** Both parties' evidence, each read at its writer's place, in the record's order. */
  async #evidenceOf(id, p) {
    const parties = [...new Set([p.parties?.proposer, p.parties?.acceptor].filter((w) => typeof w === "string" && w && !w.includes("/")))];
    const lists = await Promise.all(parties.map(async (w) => {
      const at = evidencePath(id, w);
      const objs = await withPayloads(this.chain, (await this.chain.list(at)).filter((o) => o.path === at));
      // A party speaks only for itself: an entry saying it is `by` someone else is dropped.
      return objs.filter((o) => o.author === w && o.payload?.id === id && o.payload?.by === w);
    }));
    const order = (o) => o.block ?? Number.MAX_SAFE_INTEGER;
    return lists.flat().sort((a, b) => order(a) - order(b));
  }

  /** Acceptance, lock, ruling and evidence for the agreement this proposal opened. */
  async #entries(id, p) {
    const [acceptance, ruling, evidence, lock] = await Promise.all([
      this.#entryBy(id, p.parties?.acceptor, "acceptance"),
      this.#entryBy(id, p.adjudicator, "ruling"),
      this.#evidenceOf(id, p),
      this.#paymasterIdentities(p.paymaster).then(async (ids) => {
        for (const w of ids) { const o = await this.#entryBy(id, w, "lock"); if (o) return o; }
        return null;
      }),
    ]);
    return { acceptance, lock, ruling, evidence };
  }

  #paymaster(origin, route, body) { return this.#json(`${origin.replace(/\/+$/, "")}${route}`, body); }

  async #json(url, body) {
    const r = body === null
      ? await this.http(url, { method: "GET" })
      : await this.http(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new AgreementError(j.error || `http_${r.status}`, j.detail || j.reason || `${url} → ${r.status}`);
    return j;
  }
}

/** Is `o` the proposal that opens agreement `id`, written by `writer` at its own place? */
function isProposalOf(o, id, writer) {
  const p = o?.payload;
  if (!p || typeof p !== "object" || p.parties?.proposer !== writer || o.author !== writer) return false;
  try { return agreementId(p) === id; } catch { return false; }
}

/** The latest obligation deadline (UNIX seconds), or null when none has one. */
export function latestDeadline(obligations) {
  const d = (obligations || []).map((o) => o.deadline_at).filter(Number.isFinite);
  return d.length ? Math.max(...d) : null;
}

/** price + fees + contribution, in minor units. */
export function totalOf(terms) {
  const price = money(terms.price.amount);
  const fees = money(terms.fees?.paymaster ?? "0") + money(terms.fees?.adjudicator ?? "0");
  return price + fees + contributionOf(terms.contribution, price);
}

/**
 * The contribution in minor units, for a price in minor units.
 *
 * `fn` combines the two operands: `max` (the usual floor — "1bp, or at least a
 * cent"), `min` (a ceiling on both), or absent for a single operand. Kept as
 * STRUCTURE rather than an expression string so a chain policy can pin `fn` and
 * bound each operand with plain value conditions — no parser in the policy
 * language. See the SBO Policy Specification, "Payload-field conditions".
 */
export function contributionOf(c, priceMinor) {
  if (!c) return 0;
  const pct = c.percentage == null ? null : Math.ceil((priceMinor * Number(c.percentage)) / 100);
  const abs = c.amount == null ? null : money(c.amount);
  if (pct == null && abs == null) return 0;
  if (pct == null) return abs;
  if (abs == null) return pct;
  if (c.fn === "max") return Math.max(abs, pct);
  if (c.fn === "min") return Math.min(abs, pct);
  // Both operands present with no `fn` is ambiguous — refuse rather than guess.
  throw new AgreementError("contribution_fn_required");
}

/**
 * The chain-enforced contribution floor, mirrored client-side: `max(1 cent, 1bp)`.
 * Kept in step with the root policy (`crates/genesis`, bean browserid-pay-er8j).
 */
export const CONTRIBUTION_FLOOR = { amount: "0.01", percentage: 0.01 };

/**
 * Normalize a contribution to the object that goes on chain and into the terms.
 *
 * The root policy requires `fn`, `amount` and `percentage` to all be PRESENT and
 * at or above the floor — a missing field fails closed and the proposal is
 * refused on chain. So all three are always emitted, and a caller asking for
 * less than the floor is raised to it rather than silently rejected later by the
 * daemon.
 */
export function normalizeContribution(c) {
  if (c?.fn != null && c.fn !== "max") {
    // `min` would let a proposal pay the smaller operand, so the chain pins
    // `max`. Fail here rather than at submit, where the error is opaque.
    throw new AgreementError("contribution_fn_unsupported");
  }
  const amountMinor = Math.max(c?.amount != null ? money(c.amount) : 0, money(CONTRIBUTION_FLOOR.amount));
  const percentage = Math.max(Number(c?.percentage ?? 0), CONTRIBUTION_FLOOR.percentage);
  return { recipient: c?.recipient ?? null, fn: "max", amount: fmt(amountMinor), percentage };
}

function defaultVerify(http) {
  let verifier;
  return async (presentation, audience) => {
    if (!verifier) {
      const { createVerifier } = await import("@browserid-ng/verify");
      verifier = createVerifier({ fetch: http });
    }
    return verifier.verify(presentation, audience);
  };
}

async function defaultObtainWarrants(self, grants) {
  const { requestWarrants } = await import("@browserid-ng/agent");
  const pending = await requestWarrants(self.broker, {
    deviceCert: self.agent.deviceCert, identity: self.email,
    grants: grants.map((g) => ({ audience: g.audience, scopes: g.scopes })),
    message: grants.some((g) => g.audience.includes("/agreements/"))
      ? "Enter an agreement on your behalf (and record it on the browserid-pay ledger)."
      : "Record agreements and attestations on the browserid-pay ledger.",
    http: self.http,
  });
  self.onApproveUrl(pending.verificationUriComplete || pending.verificationUri);
  const granted = await pending.wait();
  for (const g of granted) self.agent.addGrant(g.grant);
  const held = self.agent.warrantedAudiences();
  for (const g of grants) if (!held.includes(g.audience)) throw new AgreementError("warrant_not_granted", g.audience);
}

// ---- evidence patterns: pure helpers ---------------------------------------------

/** `sha256:<hex>` over a string, or the canonical JSON of an object. */
export function contentCommitment(content) {
  return "sha256:" + sha256hex(Buffer.from(typeof content === "string" ? content : canonicalize(content)));
}

function defaultManifest(content) {
  if (Array.isArray(content)) return { count: content.length, items: content.slice(0, 64).map((c, i) => ({ name: typeof c === "string" ? c.slice(0, 120) : c?.name || c?.title || `item ${i + 1}`, size: Buffer.byteLength(typeof c === "string" ? c : canonicalize(c)) })) };
  if (content && typeof content === "object") return { count: Object.keys(content).length, items: Object.keys(content).slice(0, 64).map((k) => ({ name: k, size: Buffer.byteLength(canonicalize(content[k])) })) };
  return { count: 1, items: [{ name: "content", size: Buffer.byteLength(String(content)) }] };
}

/**
 * Obligation states (docs/specs/evidence-patterns.md "Milestone deadlines").
 * Pure: `terms.obligations` × evidence × clock. Exported for tests.
 *
 * kind (default "deliverable"): "input" is met by a receipt (ok) for a handoff
 * of that obligation (a handoff with no receipt is "handed_off"); "deliverable"
 * by a delivery from `by`; "payment" by the escrow lock. `depends_on` (index)
 * blocks the obligation until its dependency is met, and slides its deadline
 * by the dependency's lateness (met after its own deadline).
 */
function other(me, parties = {}) {
  return [parties.proposer, parties.acceptor].filter(Boolean).find((x) => x !== me) || "the other party";
}


/**
 * Does the agent hold a warrant for `audience` covering every scope in `want`?
 *
 * `Agent` has `warrantCovers`; `DeviceAgent` — the paired model the MCP server
 * uses — does not, and exposes only `storedGrants()`. So read the scopes out of
 * the held warrant ourselves. The warrant is a JWT and we only need its claims:
 * this is not a security check (the daemon verifies for real), just "did we
 * already ask for this?".
 *
 * A missing or unreadable warrant counts as NOT covering, so the worst case is
 * asking the human to approve something they already approved — far better than
 * the alternative, which is writing with an insufficient warrant and getting
 * "signer carries no valid attribution" back.
 *
 * TODO: `DeviceAgent.warrantCovers` belongs in @browserid-ng/agent; drop this
 * once it exists.
 */
export function warrantCoversScopes(agent, audience, want) {
  if (!want?.length) return agent.warrantedAudiences().includes(audience);
  if (typeof agent.warrantCovers === "function") return agent.warrantCovers(audience, want);
  if (!agent.warrantedAudiences().includes(audience)) return false;
  if (typeof agent.storedGrants !== "function") return true; // cannot tell; assume held
  const entry = agent.storedGrants().find((g) => g.audience === audience);
  const held = entry ? warrantScopes(entry.grant) : null;
  if (!held) return true; // unreadable: do not nag on every write
  return want.every((w) => held.some((h) => scopeEntryEq(h, w)));
}

/** The `scopes` claim of a stored `warrant~config_cert`, or null if unreadable. */
function warrantScopes(grant) {
  try {
    const jwt = String(grant).split("~")[0];
    const claims = JSON.parse(Buffer.from(jwt.split(".")[1], "base64url").toString("utf8"));
    return Array.isArray(claims.scopes) ? claims.scopes : null;
  } catch {
    return null;
  }
}

export function deriveObligations(obligations, { evidence = [], lock = false, now, parties = {}, roles = {}, responseWindow = DEFAULT_RESPONSE_WINDOW } = {}) {
  // `now` is the RECORD's current time (UNIX seconds) and is REQUIRED — no
  // default, and never the local clock. Each evidence entry carries `block`
  // (its place in the record's order, used only to sort) and `time` (when the
  // record included it; absent until it is confirmed). A caller that cannot
  // read the record's time must fail closed rather than have one invented.
  if (!Number.isFinite(now)) throw new AgreementError("deriveObligations needs the record's current time (UNIX seconds)");
  const respondSecs = windowSecs(responseWindow) ?? windowSecs(DEFAULT_RESPONSE_WINDOW);
  const ofObligation = (kind, i, by) => evidence.filter((e) => e.kind === kind && (e.obligation === undefined ? (by === undefined || e.by === by) : e.obligation === i));
  const out = obligations.map((o, i) => ({ index: i, by: o.by, what: o.what, kind: o.kind || "deliverable", deadline_at: o.deadline_at ?? null, depends_on: o.depends_on ?? null }));
  // First pass: WHEN was each obligation met, by the record's time for the
  // entry that met it. An entry that is not confirmed has no time and cannot
  // have met anything — `null`, never a default.
  const metAt = (o) => {
    const inputs = ofObligation("handoff", o.index, o.by);
    if (o.kind === "input") {
      const receipts = evidence.filter((e) => e.kind === "receipt" && e.ok === true && inputs.some((h) => h.id === e.handoff));
      // Only CONFIRMED receipts count: one still pending has not landed.
      const landed = receipts.filter((r) => Number.isFinite(r.time));
      if (landed.length) return { met: true, at: Math.min(...landed.map((r) => r.time)) };
      if (receipts.length) return { met: false, handed_off: true, pending: true };
      if (inputs.length) return { met: false, handed_off: true, contested: evidence.some((e) => e.kind === "receipt" && e.ok === false && inputs.some((h) => h.id === e.handoff)) };
      return { met: false };
    }
    if (o.kind === "payment") return { met: lock, at: null };
    // A delivery COMMITMENT is not yet a delivery: it starts the recipient's
    // response window. Silence past it is deemed acceptance; an explicit
    // refusal contests it; a later delivery is a cure and restarts the clock.
    // Only the LATEST delivery and any answer after it matter.
    // Order by the RECORD: `block` is its order key, and position in the
    // (record-ordered) evidence list breaks ties. Unconfirmed entries sort
    // last. Times are not used to sort, and a time inside a payload is never
    // used at all — it is the writer's claim about itself.
    const rank = (e) => [e.block ?? Number.MAX_SAFE_INTEGER, e.seq];
    const ordered = evidence.map((e, seq) => ({ ...e, seq }))
      .sort((a, b) => { const [x1, y1] = rank(a), [x2, y2] = rank(b); return x1 !== x2 ? x1 - x2 : y1 - y2; });
    // WHICH obligation a delivery is for. A delivery may tag itself
    // (`obligation: i`), exactly as a handoff does. An UNTAGGED delivery used
    // to count for every deliverable the same party owed — so one delivery
    // against a two-milestone agreement marked both met, including the final
    // one, and the payer's only ways out were to pay for work not yet done or
    // to post a `not_met` that was not true (browserid-pay-07w7). An untagged
    // delivery now counts for the party's FIRST deliverable only; later
    // milestones need their own, and a re-delivery still re-anchors the one it
    // belongs to.
    const firstDeliverableOf = (by) =>
      obligations.findIndex((x) => (x.kind || "deliverable") === "deliverable" && (by === undefined || x.by === by));
    const mine = (e) => e.kind === "delivery" && (o.by === undefined || e.by === o.by)
      && (e.obligation !== undefined ? e.obligation === o.index : o.index === firstDeliverableOf(o.by));
    const answers = (e) => e.kind === "acknowledgement" && e.by !== o.by;
    if (!ordered.some(mine)) return { met: false };

    // Walk the exchange and find the ANCHOR: the delivery the clock runs from.
    // A re-delivery only re-anchors when it answers a `not_met` complaint — the
    // deliverer conceding the work was wrong and trying again. `not_received`
    // re-anchors nothing, because it is the unfalsifiable claim and must buy no
    // time; that is what stops "I never got it" being a stall.
    let anchor = null, lastAnswer = null, pendingNotMet = false;
    for (const e of ordered) {
      if (mine(e)) {
        if (anchor === null || pendingNotMet) anchor = e;
        pendingNotMet = false;
        lastAnswer = null;
      } else if (answers(e)) {
        lastAnswer = e;
        if (e.ok === false && (e.reason || "not_met") === "not_met") pendingNotMet = true;
      }
    }
    if (lastAnswer && lastAnswer.ok !== false) return { met: true, at: lastAnswer.time ?? anchor.time ?? Infinity };

    // An anchor with no time has not landed: the response window cannot start
    // from a write nobody can see, so it starts no earlier than now.
    return { met: false, delivered: true, anchor_at: anchor.time ?? now, lastAnswer };
  };
  const status = out.map(metAt);
  // Second pass: effective deadlines (slid by a dependency's lateness) and state.
  const effectiveDeadline = (o) => {
    if (o.deadline_at == null) return null;
    if (o.depends_on == null || !out[o.depends_on]) return o.deadline_at;
    const dep = out[o.depends_on], ds = status[o.depends_on];
    if (!ds.met || dep.deadline_at == null || !Number.isFinite(ds.at)) return o.deadline_at;
    // Slide by the dependency's lateness, in seconds.
    return o.deadline_at + Math.max(0, ds.at - dep.deadline_at);
  };
  const other = (who) => {
    const ps = [parties.proposer, parties.acceptor].filter(Boolean);
    return ps.find((x) => x !== who) || null;
  };
  return out.map((o, i) => {
    const st = status[i];
    const deadline = effectiveDeadline(o);
    // The clock that actually governs a delivered obligation: the agreement's
    // own deadline, pulled IN by the response window when the delivery was
    // early. It can never push the deadline out — delivering half an hour
    // before it does not buy an extra hour.
    const responseDeadline = st.delivered ? st.anchor_at + respondSecs : null;
    const clock = st.delivered
      ? (deadline == null ? responseDeadline : Math.min(deadline, responseDeadline))
      : deadline;

    let state;
    if (st.met) state = "met";
    else if (st.delivered) {
      // Refused and not yet re-delivered.
      if (st.lastAnswer?.ok === false) state = "contested";
      // Past the clock with no answer: nothing is settled and nothing is paid;
      // the only way on is a dispute.
      else if (clock != null && now > clock) state = "unanswered";
      else state = "delivered";
    } else if (st.contested) state = "contested";
    else if (o.depends_on != null && !status[o.depends_on]?.met) state = "blocked";
    else if (st.handed_off) state = "handed_off";
    else if (deadline != null && now > deadline) state = "late";
    else state = "pending";

    const reason = st.lastAnswer?.ok === false ? (st.lastAnswer.reason || "not_met") : null;
    return { ...o, effective_deadline_at: deadline, state,
      met_at: st.met && Number.isFinite(st.at) ? st.at : null,
      ...(st.delivered ? { response_due_at: clock } : {}),
      ...(reason ? { contest_reason: reason } : {}),
      // `unanswered` deliberately names nobody: silence is not yet anyone's
      // fault, and which way it goes is what the dispute is for. A `not_met`
      // contest sits with the party who raised it; `not_received` likewise,
      // though it buys them no time.
      dispute_right: state === "late" || state === "contested" ? other(o.by) : null };
  });
}
