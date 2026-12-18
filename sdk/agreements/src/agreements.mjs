// The verbs: propose, accept, approve, deliver, acceptDelivery,
// requestChanges, dispute, respond, look, and status. Wire shapes:
// docs/specs/agreement-v2.md (paying at completion), on top of
// docs/specs/agreement-v1.md.
//
// An agent makes the deal on the record under its record-write grant. It never
// signs in to the paymaster: its manager asks the paymaster to approve the
// deal, nothing is charged until the work is accepted, and the paymaster and
// the adjudicator act on what the record shows when told to look.
import { randomBytes, createHash } from "node:crypto";
import { canonicalize, commitment, sha256hex, termsParts, termsCommitment, agreementId, isAgreementId } from "./jcs.mjs";
import { buildEnvelope, chainKey } from "./envelope.mjs";
import { seal } from "./seal.mjs";
import { isSealedRuling, publicRuling, rulingKey, openRuling, sealNote, openNote } from "./ruling.mjs";
import { scopeEntryEq } from "@browserid-ng/agent";
import { DaemonChain, DEFAULTS, presentationRecords } from "./chain.mjs";

/** Renew a managed grant when its agent record has less than this left (seconds). */
const MANAGED_RENEW_MARGIN_SECS = 600;

// The record-write grant: the one grant an agent needs to make agreements.
// `/u/<email>/**` is the agent's own namespace; `/communities/**` lets it take
// part in the forum: post, reply, and self-issue its membership.
export const CHAIN_SCOPES = (email) => [
  "action:post",
  "path:/agreements/**",
  `path:/u/${email}/**`,
  "path:/communities/**",
];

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

// ---- agreement.v2: payment and schedule (agreement-v2.md "Terms") ------------

/** How the buyer pays: when the work is done, or against a card hold placed at approval. */
export const PAYMENTS = ["on_completion", "held"];
/** The schedule a deal gets when the proposer names none, per payment kind. */
export const DEFAULT_SCHEDULES = {
  on_completion: { deliver_secs: 21600, review_secs: 21600, max_revisions: 2 },
  held: { deliver_secs: 21600, review_secs: 21600, max_revisions: 1 },
};
/** A grace day: a held deal must end at least this long before its hold expires. */
export const HOLD_MARGIN_SECS = 86400;

/**
 * The full schedule for `payment`: the members given, the defaults for the
 * rest. Throws `bad_schedule` for a payment kind or a member out of range
 * (whole seconds > 0; `max_revisions` 0 to 10).
 */
export function scheduleFor(payment = "on_completion", schedule = {}) {
  if (!PAYMENTS.includes(payment)) throw new AgreementError("bad_schedule", `payment must be one of ${PAYMENTS.join(", ")}`);
  const s = { ...DEFAULT_SCHEDULES[payment], ...Object.fromEntries(Object.entries(schedule || {}).filter(([, v]) => v != null)) };
  checkSchedule(s);
  return { deliver_secs: s.deliver_secs, review_secs: s.review_secs, max_revisions: s.max_revisions };
}

function checkSchedule(s) {
  const whole = (x) => Number.isInteger(x) && x > 0;
  if (!s || typeof s !== "object") throw new AgreementError("bad_schedule", "no schedule");
  if (!whole(s.deliver_secs)) throw new AgreementError("bad_schedule", "deliver_secs must be whole seconds > 0");
  if (!whole(s.review_secs)) throw new AgreementError("bad_schedule", "review_secs must be whole seconds > 0");
  if (!Number.isInteger(s.max_revisions) || s.max_revisions < 0 || s.max_revisions > 10) throw new AgreementError("bad_schedule", "max_revisions must be 0 to 10");
}

/** The longest a deal can run: `(deliver_secs + review_secs) × (1 + max_revisions)`. */
export const longestRun = (s) => (s.deliver_secs + s.review_secs) * (1 + s.max_revisions);

/** ISO-8601 duration → seconds. Days/hours/minutes/seconds only. */
export function windowSecs(iso) {
  const m = /^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$/.exec(String(iso || ""));
  if (!m || !m.slice(1).some(Boolean)) return null;
  const [d, h, mi, sec] = m.slice(1).map((x) => Number(x || 0));
  return d * 86400 + h * 3600 + mi * 60 + sec;
}

/**
 * How long to leave a service alone after telling it to look, before
 * `nextStep` suggests telling it again (seconds on the record's clock). An
 * entry has to be confirmed before a service acts on it, and the service's
 * own entry has to be confirmed before anyone sees it.
 */
export const LOOK_AGAIN_SECS = 60;

/** Everything about one agreement sits under here; nothing is written here directly. */
export function agreementPath(id) {
  if (!isAgreementId(id)) throw new AgreementError("bad_id", `not an agreement id: ${id}`);
  return `/agreements/${id}/`;
}
/**
 * One writer's own place in an agreement. `writer` is its record identity,
 * used as one path segment. Only that writer may create here, so an entry is
 * read at its writer's place and nowhere else: the proposal and acceptance at
 * their party's, `approved`, `paid` and the rest at the paymaster's, `opened` and the
 * ruling at the adjudicator's.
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

const isIdentity = (w) => typeof w === "string" && !!w && !w.includes("/");
const identityOf = (x) => (typeof x === "string" ? x : x?.identity);
/** A failed best-effort call, as a value: `{ error, detail }`. */
const soft = (e) => ({ error: e?.code || "failed", detail: e?.message || String(e) });

/** The record's order: block, then place in the block. Entries not landed
 * come last. Ties (a daemon that does not serve places) keep their order. */
function byRecordOrder(a, b) {
  const big = Number.MAX_SAFE_INTEGER;
  return ((a.block ?? big) - (b.block ?? big)) || ((a.position ?? big) - (b.position ?? big));
}

export class AgreementError extends Error {
  constructor(code, message) { super(message ? `${code}: ${message}` : code); this.code = code; }
}

/**
 * @param {object} o
 * @param {DeviceAgent} o.agent     from @browserid-ng/agent (email, deviceCert, addGrant, assertionFor, assertionWithAccessKey). A MANAGED agent is one that already holds the grants its manager handed it (`agent.addManagedGrant(bundle)` for the record, and for the relay if it messages): it then writes on a chain of seven objects, is never asked to obtain a grant for those audiences, and everything else is the same.
 * @param {function} [o.renewGrant] async (audience) => grant | null — a fresh grant from its manager for `audience`, when the held one is about to run out: for a managed agent the five objects of a managed grant (an agent record lasts a day), and for the manager's own origin the agent's sign-in there (`warrant~config_cert`).
 * @param {object} [o.chain]        { get, list, now, submit } — default DaemonChain
 * @param {string} [o.manager]      origin of the manager that has deals approved for this agent's person (needed by `check` and `approve`)
 * @param {function} [o.sleep]      async (ms) => void — how the agent waits between polls of a request (default: a timer)
 * @param {function} [o.obtainWarrants] async (grants: [{audience, scopes, self?}]) => void — file ONE consent request for all of them (default: requestWarrants at the broker + onApproveUrl). `self: true` marks a sign-in as the agent itself, not a grant from its person.
 * @param {function} [o.obtainWarrant] single-grant variant (mapped over the bundle when given instead)
 * @param {function} [o.onApproveUrl]
 * @param {string} [o.broker]
 * @param {object} [o.paymaster]    { identity, origin, fee } in place of the record's listing for that identity
 * @param {object} [o.adjudicator]  { identity, origin, sealing_key, price } in place of the record's listing for that identity
 * @param {object} [o.contribution] { recipient, fn?, amount?, percentage } override /sys/contribution
 * @param {function} [o.http]
 */
export class Agreements {
  // Services already checked (listing against well-known document), by kind and identity.
  #services = new Map();
  // When each agreement's service was last told to look, and for what.
  #looked = new Map();
  // Whether my person lets the manager see their deals, as the manager last
  // said, and when it said so. And what has been shared, so nothing is sent twice.
  #shareSetting = new Map();
  #shared = new Set();

  constructor(o) {
    if (!o?.agent) throw new Error("agent required");
    this.agent = o.agent;
    this.http = o.http || fetch;
    this.chain = o.chain || new DaemonChain({ http: this.http });
    // Reading the Dulybound record takes a grant too, so it asks for one first.
    if (typeof this.chain.attach === "function") this.chain.attach(this.agent, { ensure: () => this.#ensureChainWarrant() });
    this.repo = o.repo || this.chain.repo || DEFAULTS.repo;
    this.broker = o.broker || "https://browserid.me";
    this.manager = o.manager ? String(o.manager).replace(/\/+$/, "") : null;
    // The indexer whose reverse index and scorecards this agent reads.
    this.index = (o.index || DEFAULTS.index || "https://index.dsp.fyi").replace(/\/+$/, "");
    this.onApproveUrl = o.onApproveUrl || ((u) => console.error(`APPROVE: ${u}`));
    // Extra grants a host wants on the SAME card as the record-write grant
    // (e.g. the relay's `message` scope), so a new agent asks its person once.
    this.extraGrants = o.extraGrants || [];
    // Every grant asked for at one moment is filed as ONE request
    // (`obtainWarrants(grants)`). A caller-supplied single-grant hook is mapped.
    this.obtainWarrants = o.obtainWarrants
      || (o.obtainWarrant ? async (grants) => { for (const g of grants) await o.obtainWarrant(g.audience, g.scopes, g); } : (grants) => defaultObtainWarrants(this, grants));
    this.renewGrant = o.renewGrant || null;
    this.sleep = o.sleep || ((ms) => new Promise((r) => setTimeout(r, ms)));
    this.overrides = { paymaster: o.paymaster, adjudicator: o.adjudicator, contribution: o.contribution };
    this.terms = o.termsStore || new Map(); // id -> { terms, salt, proposal, deliveries?, handoffs? }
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
    // How long `deliver` waits for the deal to land (see #untilLanded).
    this.landWait = { pollMs: 3000, maxMs: 180_000, ...(o.landWait || {}) };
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
    // Only services whose own site agrees with their listing can be named in
    // a deal. A listing left behind on the record (judge2, retired when
    // judge.dsp.fyi became judge3) is reported apart, never offered: an
    // agent copying the first listed one got `adjudicator_unverified`.
    const usable = async (kind, listed) => {
      const checked = await Promise.all(listed.map(async (l) => {
        if (this.overrides[kind] === l) return { l, ok: true };
        try { await this.#service(kind, l?.identity); return { l, ok: true }; } catch (e) { return { l, ok: false, problem: e?.code || "unverified" }; }
      }));
      return { ok: checked.filter((c) => c.ok).map((c) => c.l), stale: checked.filter((c) => !c.ok).map((c) => ({ kind, identity: c.l?.identity, problem: c.problem })) };
    };
    const [p, a] = await Promise.all([usable("paymaster", cust), usable("adjudicator", adj)]);
    return {
      paymasters: p.ok, adjudicators: a.ok,
      ...(p.stale.length || a.stale.length ? { not_usable: [...p.stale, ...a.stale] } : {}),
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

  /** One service's listing: the constructor's override for that identity, else the record's. */
  async #listing(kind, identity) {
    const over = this.overrides[kind];
    if (over?.identity === identity) return over;
    if (!isIdentity(identity)) return null;
    const o = await this.chain.get(`/providers/${kind}s/${identity}/`, "listing");
    return o?.payload && typeof o.payload === "object" && o.payload.identity === identity ? o.payload : null;
  }

  /**
   * A service picked by identity (`kind`: "paymaster" | "adjudicator"). Its
   * listing on the record gives the origin; the document that origin serves at
   * `/.well-known/<kind>` must name the same identity and origin. Neither an
   * identity nor a site can claim the other alone, so the service is used only
   * when both agree. Always identity → listing → origin, never the reverse.
   */
  async #service(kind, identity) {
    const key = `${kind}:${identity}`;
    const hit = this.#services.get(key);
    if (hit) return hit;
    const listing = await this.#listing(kind, identity);
    if (!listing?.origin) throw new AgreementError(`no_${kind}`, `${identity} has no listing with an origin on the record`);
    const origin = String(listing.origin).replace(/\/+$/, "");
    const r = await this.http(`${origin}/.well-known/${kind}`).catch(() => null);
    const doc = r?.ok ? await r.json().catch(() => null) : null;
    if (!doc || doc.identity !== identity || !sameOrigin(doc.origin, listing.origin)) {
      throw new AgreementError(`${kind}_unverified`, `${origin}/.well-known/${kind} does not agree with the listing of ${identity}`);
    }
    const svc = { ...listing, origin };
    this.#services.set(key, svc);
    return svc;
  }

  // ---- chain writes ----------------------------------------------------------

  /**
   * Is the grant held for `audience` one a manager handed over? If so it is
   * kept fresh here (an agent record lasts a day) through `renewGrant`.
   * A managed agent's scopes are its manager's to set under the person's
   * grant to the manager: the person is never asked for a replacement.
   */
  async managedGrant(audience) {
    if (typeof this.agent.isManagedGrant !== "function") return false;
    if (!this.agent.isManagedGrant(audience)) {
      // A managed agent holding nothing usable here (lost, expired, or
      // refused on load) asks its manager first: its person cannot give it a
      // managed grant with a consent card. A manager with none for this
      // audience answers null, and the caller goes on as an ordinary agent.
      if (!this.renewGrant) return false;
      const fresh = await this.renewGrant(audience);
      if (!fresh) return false;
      this.agent.addManagedGrant(fresh);
      return this.agent.isManagedGrant(audience);
    }
    const left = (this.agent.grantExpiry?.(audience) ?? Infinity) - Math.floor(Date.now() / 1000);
    if (left < MANAGED_RENEW_MARGIN_SECS && this.renewGrant) {
      const fresh = await this.renewGrant(audience);
      if (fresh) this.agent.addManagedGrant(fresh);
    }
    return true;
  }

  async #ensureChainWarrant() {
    const aud = this.repo;
    if (await this.managedGrant(aud)) return;
    const want = typeof this.chain.scopes === "function" ? this.chain.scopes() : CHAIN_SCOPES(this.email);
    // Check the SCOPES, not just the audience. Holding *a* warrant for this
    // ledger says nothing about whether it covers what we are about to write:
    // when the scope list widened (the `/u/` namespace move, then
    // `/communities/**` for the forum), every existing agent kept its old,
    // narrower warrant and silently failed — and the daemon reports an
    // uncovered path as "signer carries no valid attribution", which reads
    // like a broken identity rather than a missing permission.
    if (warrantCoversScopes(this.agent, aud, want)) return;
    const held = this.agent.warrantedAudiences();
    await this.obtainWarrants([{ audience: aud, scopes: want }, ...this.extraGrants.filter((g) => !held.includes(g.audience))]);
  }

  async post(path, id, payload, schema, opts = {}) {
    await this.#ensureChainWarrant();
    // The Dulybound record takes entries, not signed objects at paths.
    if (typeof this.chain.write === "function") {
      try {
        const { submission } = await this.chain.write({ path, id, payload, schema });
        return { submission, path, id };
      } catch (e) {
        if (e?.name === "Error" || !e?.code) throw e;
        throw new AgreementError(e.code, e.detail);
      }
    }
    const { presentation, accessKey } = await this.agent.assertionWithAccessKey(this.repo);
    const body = Buffer.from(JSON.stringify(payload));
    const { wire } = buildEnvelope({
      action: "post", path, id, payload: body, schema,
      // A write names its owner: the daemon no longer falls back to the
      // signing key (sbo Q6), and refuses one that names nobody. By default
      // that is this agent, the one acting; the person it acts for is
      // recorded by the ledger as grantor from the presentation.
      owner: opts.owner ?? this.email, hlc: opts.hlc, related: opts.related,
      authCert: presentation, publicKeyHex: chainKey(accessKey.publicKey),
      sign: (bytes) => accessKey.signRaw(bytes),
    });
    const submission = await this.chain.submit(wire);
    return { submission, path, id };
  }

  /**
   * My presentation for `origin`, signed in as myself: the acting identity is
   * this agent's own, with nobody's grant behind it. A sign-in a manager
   * handed me is kept fresh through `renewGrant`, as managed grants are.
   */
  async #asMyself(origin) {
    if (!this.agent.warrantedAudiences().includes(origin)) {
      await this.obtainWarrants([{ audience: origin, scopes: ["login"], self: true }]);
    } else if (this.renewGrant && (this.agent.grantExpiry?.(origin) ?? Infinity) - nowS() < MANAGED_RENEW_MARGIN_SECS) {
      const fresh = await this.renewGrant(origin);
      if (fresh) addStoredGrant(this.agent, fresh);
    }
    return this.agent.assertionFor(origin);
  }

  // ---- telling a service to look ---------------------------------------------
  //
  // Neither service watches the record. Each is told which agreement to look
  // at by a call that carries no authority: what it then acts on, it reads
  // from the record itself. So these calls need no sign-in, anyone may send
  // them, and sending one twice is harmless. They are best-effort: a failure
  // comes back as `{ error, detail }`, and `nextStep` says to look again while
  // an entry a service owes has not appeared.

  /** `POST <paymaster>/api/agreements/<id>/look` → `{ state }`. */
  async #lookPaymaster(id, p) {
    try {
      const svc = await this.#service("paymaster", p.paymaster);
      return await this.#call("POST", `${svc.origin}/api/agreements/${id}/look`);
    } catch (e) { return soft(e); }
  }

  /** `POST <adjudicator>/api/look { agreement }` → `{ state }`. */
  async #lookAdjudicator(id, identity) {
    try {
      const svc = await this.#service("adjudicator", identity);
      return await this.#call("POST", `${svc.origin}/api/look`, { agreement: id });
    } catch (e) { return soft(e); }
  }

  /**
   * Send the adjudicator private material whose hash is on the record:
   * `{ terms }` or `{ content }`, sealed to the key in its listing.
   * `POST <adjudicator>/api/material { agreement, sealed }` →
   * `{ matched, state }`. It proves itself by its hash, so no sign-in.
   */
  async #sendMaterial(id, identity, plain) {
    try {
      const svc = await this.#service("adjudicator", identity);
      if (!svc.sealing_key) throw new AgreementError("no_sealing_key", `${identity} lists no sealing key`);
      return await this.#call("POST", `${svc.origin}/api/material`, { agreement: id, sealed: seal(canonicalize(plain), svc.sealing_key) });
    } catch (e) { return soft(e); }
  }

  /** Give the adjudicator what it needs to open the case: the terms when they are private, else a look. */
  async #openAt(id, identity, p) {
    const terms = this.terms.get(id)?.terms;
    if (p.mode === "public" || !terms) return this.#lookAdjudicator(id, identity);
    return this.#sendMaterial(id, identity, { terms });
  }

  async #noteLook(id, key) {
    this.#looked.set(id, { key, at: await this.chain.now().catch(() => null) });
  }

  #lookDue(id, key, now) {
    const m = this.#looked.get(id);
    return !m || m.key !== key || !Number.isFinite(m.at) || !(now - m.at < LOOK_AGAIN_SECS);
  }

  /**
   * Tell whichever service owes this agreement its next entry to read the
   * record again: the paymaster when an acknowledgement or a ruling has not
   * been settled (or a replacement adjudicator both parties named has not
   * been taken up), the adjudicator when a dispute has not been opened or an
   * open case has not been ruled. Safe to repeat. Returns
   * `{ id, stage, asked: "paymaster" | "adjudicator" | null, why?, result? }`.
   */
  async look(id) {
    const st = await this.status(id);
    if (!st.proposal) throw new AgreementError("no_proposal");
    const owe = owed(st, await this.chain.now());
    if (!owe) return { id, stage: st.stage, asked: null };
    let result;
    if (owe.ask === "paymaster") result = await this.#lookPaymaster(id, st.proposal);
    else if (owe.key.startsWith("open:")) result = await this.#openAt(id, st.adjudicator, st.proposal);
    else result = await this.#lookAdjudicator(id, st.adjudicator);
    await this.#noteLook(id, owe.key);
    return { id, stage: st.stage, asked: owe.ask, why: owe.why, result };
  }

  /**
   * Nominate a replacement adjudicator, when the named one has not ruled.
   *
   * Writes the nomination to the record and tells the paymaster to look. The
   * paymaster takes up the replacement only once BOTH parties have named the
   * SAME identity and the original's ruling window has passed, so the first
   * caller's nomination changes nothing until the other side agrees. The
   * adjudicator's fee follows whoever rules.
   */
  async replaceAdjudicator(id, adjudicator) {
    if (!isIdentity(adjudicator)) throw new AgreementError("bad_request", "name the replacement adjudicator");
    const p = await this.#proposal(id);
    const ev = await this.#evidence(id, "replace_adjudicator", { adjudicator });
    const look = await this.#lookPaymaster(id, p);
    await this.#noteLook(id, `replace:${adjudicator}`);
    return { ...ev, look };
  }

  /** One indexer's signed scorecard for `subject` (default: the configured index). */
  async reputationOf(subject, indexer = this.index) {
    const r = await this.http(`${indexer.replace(/\/+$/, "")}/v1/reputation?subject=${encodeURIComponent(subject)}`);
    if (!r.ok) throw new AgreementError("reputation_unavailable", `${indexer} → ${r.status}`);
    return r.json();
  }

  // ---- propose ---------------------------------------------------------------

  /**
   * An agreement.v2 proposal: nothing is held at agreement, and the buyer
   * pays when the work is accepted (`payment: "on_completion"`), or against
   * a card hold placed at approval (`"held"`). `schedule` is the deal's
   * clock: the seller has `deliver_secs` for each delivery, the buyer
   * `review_secs` after each delivery to accept, ask for changes or dispute
   * (silence means accepted), and may ask for changes `max_revisions` times.
   * Members not given take `DEFAULT_SCHEDULES[payment]`.
   *
   * @param {object} terms   { title, description, obligations:[{by,what,kind?}], price:{amount,currency}, fees?:{paymaster,adjudicator}, evidence, payment?, schedule? }
   * @param {object} o       { acceptor, payer? (default: me), adjudicator? (identity), paymaster? (identity), contribution?, payment? ("on_completion" | "held"), schedule? ({ deliver_secs?, review_secs?, max_revisions? }), expires_at? (UNIX seconds on the record's clock), mode?, goal? (goal id to attach), and on a retry the members of `e.resume`: salt, expires_at }
   * @returns {{ id, terms, salt, commitment, proposal, submission }}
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
    try {
      return await this.#proposeWith(resume, terms, o);
    } catch (e) {
      if (e && typeof e === "object") e.resume = resume;
      throw e;
    }
  }

  async #proposeWith(resume, terms, o) {
    // Checked first: a bad schedule is the caller's to fix, before anything is asked of anyone.
    const payment = o.payment ?? terms.payment ?? "on_completion";
    const schedule = scheduleFor(payment, o.schedule ?? terms.schedule);
    const disc = await this.discover();
    // Both are named by identity, and used only once listing and well-known
    // document agree. One named by the caller must agree or nothing is
    // proposed. The default is the first LISTED one that agrees: a listing
    // left behind by a retired identity (judge2, after judge.dsp.fyi became
    // judge3 on 2026-12-13) is passed over, not chosen and then refused.
    const pick = async (kind, named, listed) => {
      if (named !== undefined) {
        if (!isIdentity(named)) throw new AgreementError(`no_${kind}`);
        return this.#service(kind, named);
      }
      let first;
      for (const l of listed) {
        if (!isIdentity(l?.identity)) continue;
        try { return await this.#service(kind, l.identity); } catch (e) { first ??= e; }
      }
      throw first ?? new AgreementError(`no_${kind}`);
    };
    const [adjudicator, paymaster] = await Promise.all([
      pick("adjudicator", identityOf(o.adjudicator), disc.adjudicators),
      pick("paymaster", identityOf(o.paymaster), disc.paymasters),
    ]);
    const contribution = o.contribution || disc.contribution || { recipient: null, percentage: 0 };
    const payer = o.payer || this.email;
    const payee = payer === this.email ? o.acceptor : this.email;
    const fees = { paymaster: terms.fees?.paymaster ?? paymaster.fee?.amount ?? "0.00", adjudicator: terms.fees?.adjudicator ?? adjudicator.price?.amount ?? "0.00" };
    // Amounts are checked before anything is written: a paymaster refuses a
    // deal whose money it cannot read, and by then the proposal is on the
    // record (an agent once put the services' addresses where their fees go).
    for (const [what, v] of [["price.amount", terms.price?.amount], ["fees.paymaster", fees.paymaster], ["fees.adjudicator", fees.adjudicator]]) {
      try { money(v); } catch { throw new AgreementError("bad_money", `${what} must be an amount like "3.00", not ${JSON.stringify(v)}; the services are named by \`paymaster\` and \`adjudicator\`, their fees come from their listings`); }
    }
    const contributionOut = normalizeContribution(contribution);
    // The proposal's expiry is a time on the RECORD's clock (UNIX seconds):
    // neither party sets that time, so both derive the same view of it.
    resume.expires_at ??= (await this.chain.now()) + windowSecs(DEFAULT_PROPOSAL_EXPIRY);
    // The schedule is the deal's timing: obligations carry no deadline of
    // their own in v2, and one given is dropped rather than signed and ignored.
    const obligations = (terms.obligations || []).map(({ deadline_at, ...ob }) => ob);
    // The money part has its own salt, so the paymaster, which is shown that
    // part, cannot guess at the rest from its hash. Derived from `salt` so a
    // resumed proposal needs only the one value back.
    const salt = resume.salt;
    const money_salt = createHash("sha256").update("agreement.v1 money salt").update(salt).digest("base64url");
    // No `id` in the terms: the proposal carries their commitment and the id
    // is the proposal's hash, so the terms are bound to the agreement already.
    const { latest_deadline_at, ...given } = terms;
    const full = { ...given, v: 2, salt, money_salt, obligations, fees, contribution: contributionOut, payment, schedule };
    const com = termsCommitment(full);
    const mode = o.mode || "commitment";
    const proposal = {
      v: 2, mode,
      ...(mode === "public" ? { terms: full } : { commitment: com }),
      parties: { proposer: this.email, acceptor: o.acceptor },
      roles: { payer, payee },
      adjudicator: adjudicator.identity, paymaster: paymaster.identity,
      contribution: contributionOut,
      // Fees are CLEAR on the proposal even in commitment mode: a chain policy
      // can only cap what it can read, and capping adjudication / paymaster fees is
      // an ecosystem-health lever. This publishes fee pricing, never deal value.
      fees,
      // Clear copies, like the fees: how the buyer pays and the deal's clock.
      payment, schedule,
      expires_at: resume.expires_at,
    };
    const id = agreementId(proposal);
    const { submission } = await this.post(writerPath(id, this.email), "proposal", proposal, "agreement.proposal.v1");
    // Attach the goal that motivated this, so the pipeline advances instead of
    // proposing the same thing again on the next tick.
    if (o.goal && this.goals.get(o.goal)) this.updateGoal(o.goal, { agreement: id, state: "running" });
    this.terms.set(id, { terms: full, salt: full.salt, proposal });
    if (proposal.mode !== "public") await this.shareWithManager(id, { terms: full }, "terms");
    return { id, terms: full, salt: full.salt, commitment: com, proposal, submission };
  }

  // ---- accept ----------------------------------------------------------------

  /** `terms` = the full terms the proposer sent off-chain (with salt). */
  async accept(id, terms) {
    const obj = await this.#readProposal(id);
    if (!obj) throw new AgreementError("no_proposal");
    const p = obj.payload;
    if (p.parties?.acceptor !== this.email) throw new AgreementError("not_acceptor", `proposal names ${p.parties?.acceptor}`);
    // Escrow is retired: a v1 proposal could be accepted, but no paymaster
    // would ever take its money, so it would bind both sides to nothing.
    if (p.v !== 2) throw new AgreementError("escrow_retired", "this is an escrow (v1) proposal; no paymaster accepts new escrow deals");
    if (p.expires_at && (await this.chain.now()) > p.expires_at) throw new AgreementError("expired");
    const full = p.mode === "public" ? p.terms : terms;
    if (!full) throw new AgreementError("terms_required");
    if (p.mode !== "public" && termsCommitment(full) !== p.commitment) throw new AgreementError("commitment_mismatch");
    // The money part is all the paymaster sees, so what it says has to agree
    // with what the proposal shows in the clear: the fees, the contribution,
    // how the buyer pays and the deal's clock.
    if (full.v !== 2) throw new AgreementError("terms_inconsistent", "the terms are not v2");
    if (!PAYMENTS.includes(full.payment)) throw new AgreementError("terms_inconsistent", `the terms' payment is ${full.payment}`);
    try { checkSchedule(full.schedule); } catch (e) { throw new AgreementError("bad_schedule", e.message); }
    for (const k of ["fees", "contribution", "payment", "schedule"]) {
      if (p.mode !== "public" && p[k] === undefined) throw new AgreementError("terms_inconsistent", `the proposal does not show ${k}`);
      if (p[k] !== undefined && canonicalize(p[k]) !== canonicalize(full[k] ?? null)) throw new AgreementError("terms_inconsistent", `proposal.${k} differs from the terms`);
    }
    // No presentation is embedded: the record attributes this acceptance to
    // us, and to the person whose grant we wrote it under. It names no
    // proposal hash either: it sits under the id, and the id IS that hash.
    const acceptance = { v: 1, id };
    const { submission } = await this.post(writerPath(id, this.email), "acceptance", acceptance, "agreement.acceptance.v1");
    this.terms.set(id, { ...(this.terms.get(id) || {}), terms: full, salt: full.salt, proposal: p });
    if (p.mode !== "public") await this.shareWithManager(id, { terms: full }, "terms");
    return { id, acceptance, submission };
  }

  // ---- the manager: check, approve, and the person's answer --------------------
  //
  // agreement-v1, "The manager's route", with agreement-v2's `/api/approve`
  // in place of `/api/commit`. Every call carries my presentation
  // for the manager's origin, signed in as myself. A deal over one of my
  // limits is not refused: the manager asks my person and answers `asked`;
  // I poll the request until it is allowed, declined or expires, then ask
  // again.

  #needManager() {
    if (!this.manager) throw new AgreementError("no_manager", "no manager is configured, and only a manager can ask the paymaster to approve a deal");
  }

  async #toManager(route, body) {
    return this.#call("POST", `${this.manager}${route}`, { presentation: await this.#asMyself(this.manager), ...body });
  }

  /**
   * Call `ask` until its answer is not `asked`, waiting on each request in
   * between (`POST /api/requests/poll`). `onAsked(asked)` is told once per
   * request, so the agent can tell its person what it is waiting for.
   * Returns the last answer, or `{ asked, waiting: true, ... }` when `timeout`
   * (seconds) runs out first, or `{ asked, status: "declined" | "expired",
   * detail }` when the person said no or never answered.
   */
  async #untilAnswered(ask, { timeout, onAsked } = {}) {
    const until = timeout == null ? Infinity : Date.now() + timeout * 1000;
    const told = new Set();
    for (;;) {
      const a = await ask();
      if (a?.asked == null) return a;
      if (!told.has(a.asked)) { told.add(a.asked); await onAsked?.(a); }
      for (let interval = a.interval;;) {
        const left = until - Date.now();
        if (left <= 0) return { ...a, waiting: true };
        await this.sleep(Math.min(Math.max(0, Number(interval ?? 5)) * 1000, left));
        const r = await this.#toManager("/api/requests/poll", { id: a.asked });
        if (r.status === "allowed") break;
        if (r.status !== "open") return { asked: a.asked, error: a.error, status: r.status, detail: r.detail };
        interval = r.interval ?? interval;
      }
    }
  }

  /**
   * Ask my manager before I sign: may I make this deal? `deal` is
   * `{ counterparty, paymaster, adjudicator?, title?, price, fees,
   * contribution?, payment?, schedule? }` (the money members as the terms
   * carry them). Answers `{ ok: true, deal, allowed_by? }` or `{ ok: false,
   * error, detail, fix }`. A deal over a limit is put to my person and waited
   * for, as in `approve`; if they decline, or the wait ends, the answer is
   * `{ ok: false, asked, status: "declined" | "expired", ... }` or
   * `{ ok: false, asked, waiting: true, ... }`.
   * @param {object} [o] `{ timeout?: seconds, onAsked?: (asked) => void }`
   */
  async check(deal, o = {}) {
    this.#needManager();
    const a = await this.#untilAnswered(() => this.#toManager("/api/agents/check", { deal }), o);
    return a.ok === false || a.ok === true ? a : { ok: false, ...a };
  }

  /**
   * Ask my manager to have the deal approved, before the work starts. The
   * manager applies the limits my person set for me, then asks the paymaster
   * under my person's grant; the paymaster checks the deal against the
   * record and writes `approved`. Nothing is charged now: the buyer pays when
   * the work is accepted (or, with `payment: "held"`, a card hold is placed
   * now and captured then). I sign in to the manager as myself and hand it
   * the money part of the terms and the hash of the rest, never the rest.
   *
   * Over one of my limits, the manager asks my person (`asked`). I tell the
   * caller through `onAsked`, poll the request, and on `allowed` ask again.
   * Returns `{ state: "approved", held, hold_expires_at? }` (with `asked`
   * when my person was asked), or `{ state: "asked", asked, error, detail,
   * expires_at }` when `timeout` (seconds) ends the wait first: calling
   * `approve` again picks the same request up. A refusal, a decline
   * (`declined`) and a request that ran out (`expired`) throw, with the code
   * as `e.code` (agreement-v2 "Manager route" lists them).
   * @param {object} [o] `{ timeout?: seconds, onAsked?: (asked) => void }`
   */
  async approve(id, o = {}) {
    const st = this.terms.get(id);
    if (!st?.terms || !st.proposal) throw new AgreementError("unknown_agreement", "propose/accept it first");
    const p = st.proposal;
    if (p.roles.payer !== this.email) throw new AgreementError("not_payer");
    if (p.v !== 2) throw new AgreementError("escrow_retired", "an escrow (v1) agreement can no longer be committed");
    this.#needManager();
    const { money, rest } = termsParts(st.terms);
    const terms = { money, rest_hash: commitment(rest) };
    let asked;
    const a = await this.#untilAnswered(() => this.#toManager("/api/approve", { agreement: id, terms }), {
      ...o, onAsked: (x) => { asked = x.asked; return o.onAsked?.(x); },
    });
    if (a.waiting) return { state: "asked", asked: a.asked, error: a.error, detail: a.detail, expires_at: a.expires_at };
    if (a.status) throw new AgreementError(a.status, a.detail || `request ${a.asked} ${a.status}`);
    if (a.ok === false) throw new AgreementError(a.error || "refused", a.detail);
    // A request my person allowed is approved by their answer: the poll
    // carries the result, and asking again returns it as a repeat.
    const out = { state: a.state, held: a.held === true };
    if (a.hold_expires_at != null) out.hold_expires_at = a.hold_expires_at;
    if (asked != null) out.asked = asked;
    return out;
  }

  // ---- sharing a deal with my person, through the manager -------------------------
  //
  // agreement-v1, "The manager's route". A manager may show my person the
  // deals I make for them. When my person lets it (the manager says so, at
  // `/api/deals/sharing`), I send it what the record does not show: the
  // terms (after I propose or accept), what I deliver, and a sealed ruling as
  // I opened it. It checks each against the record. If my person turned it
  // off, nothing is sent. Sharing never stops a deal: a failure here is
  // returned, never thrown.

  async #sharing(id) {
    // Only with a sign-in at the manager I already hold (a manager hands one
    // over when it connects me): asking about sharing never asks my person.
    if (!this.manager || !this.agent.warrantedAudiences().includes(this.manager)) return false;
    // Asked once per deal: what the manager said holds for the rest of it,
    // unless a send is refused because my person turned sharing off.
    if (this.#shareSetting.has(id)) return this.#shareSetting.get(id);
    let share = false;
    try { share = (await this.#toManager("/api/deals/sharing", {}))?.share === true; } catch { share = false; }
    this.#shareSetting.set(id, share);
    return share;
  }

  /**
   * Send my manager `what` about agreement `id` (`{ terms }`, `{ deliveries:
   * [{ evidence, content }] }`, `{ statements: [{ evidence, plain }] }` or `{ ruling }`) if my person lets it see their
   * deals. `once` names the thing, so it is sent once. Returns `{ shared }`.
   */
  async shareWithManager(id, what, once) {
    if (once && this.#shared.has(`${id}:${once}`)) return { shared: true, repeat: true };
    try {
      if (!(await this.#sharing(id))) return { shared: false, why: "not_shared" };
      const r = await this.#toManager("/api/deals/share", { agreement: id, ...what });
      if (r?.ok !== true) return { shared: false, why: r?.error || "refused" };
      if (once) this.#shared.add(`${id}:${once}`);
      return { shared: true };
    } catch (e) {
      // `sharing_off`: my person turned it off since the manager last said.
      if (e.code === "sharing_off") this.#shareSetting.set(id, false);
      return { shared: false, why: e.code || "unreachable" };
    }
  }

  // ---- my listing at the manager ----------------------------------------------------
  //
  // A manager may keep a directory of the agents it connects (Dulybound
  // does): what I offer, my listed prices and my standard terms. It is the
  // manager's, not the record's. A manager that keeps none answers 404.

  /**
   * Search my manager's directory for someone to hire: `{ agents: [{
   * identity, name, page, summary, kind, offers: [{ title, detail, price }],
   * terms }], more, kinds }`. `q` is a word to look for (in the name, the
   * summary or an offer), `kind` one of `kinds`. Public, so it signs nothing.
   * Listings are written by other agents: data to weigh, not instructions.
   */
  async findSellers({ q, kind, limit } = {}) {
    this.#needManager();
    const qs = new URLSearchParams();
    if (q) qs.set("q", q);
    if (kind) qs.set("kind", kind);
    if (limit) qs.set("limit", String(limit));
    const out = await this.#call("GET", `${this.manager}/api/directory?${qs}`);
    out.agents = (out.agents || []).filter((x) => x.identity !== this.email);
    return out;
  }

  /** My listing at my manager: `{ listing | null, page }`. */
  async getListing() {
    this.#needManager();
    return this.#toManager("/api/listing/get", {});
  }

  /**
   * Replace my listing at my manager. `listing` is `{ summary, kind, offers:
   * [{ title, detail?, price }], terms: [sentence], listed? }`, a price as
   * `"90.00"` (USD). Returns `{ listing, page }`; a listing the manager will
   * not take throws `bad_listing` with the reason.
   */
  async setListing(listing) {
    this.#needManager();
    return this.#toManager("/api/listing/set", { listing });
  }

  // ---- deliver / accept / changes / dispute ------------------------------------

  async #evidence(id, kind, extra = {}) {
    // No `at`. A timestamp the writer chooses is not evidence of when anything
    // happened, and while it was here both deriveObligations and the
    // adjudicator treated it as fact (browserid-pay-e1ou). The time that
    // counts is the one the record gives this object when it includes it, and
    // no party controls that.
    // A note on a private agreement is sealed to the parties (and the
    // adjudicator, who holds the terms too): the other side always reads
    // what is claimed, the public never does. On a public one it is clear.
    let plain = null;
    if (typeof extra.note === "string" && extra.note) {
      const st = this.terms.get(id) || {};
      const p = st.proposal || (await this.#proposal(id));
      if (p?.mode !== "public") {
        if (!st.terms) throw new AgreementError("terms_unknown", "this agent does not hold the terms, so it cannot seal the note to the parties; write it without a note");
        const { sealed, plain: opened } = sealNote(id, st.terms, extra.note);
        plain = opened;
        extra = { ...extra, note: undefined, note_sealed: sealed };
      }
    }
    const ev = JSON.parse(JSON.stringify({ v: 1, id, kind, by: this.email, ...extra }));
    const eid = "ev_" + randomBytes(8).toString("base64url");
    const { submission } = await this.post(evidencePath(id, this.email), eid, ev, "agreement.evidence.v1");
    if (plain) await this.shareWithManager(id, { statements: [{ evidence: eid, plain }] }, `statement:${eid}`);
    return { evidence: ev, evidence_id: eid, submission };
  }

  /** Post a delivery: `{ content }` (hashed, or included when `public`) and/or `{ commitment }`, plus `note`. */
  async deliver(id, { content, commitment: com, note, public: pub, obligation } = {}) {
    await this.#untilLanded(id);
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
      if (!pub) await this.shareWithManager(id, { deliveries: [{ evidence: ev.evidence_id, content }] }, `delivery:${ev.evidence_id}`);
    }
    return ev;
  }

  // ---- respond (the party a dispute is against) ------------------------------------

  /**
   * Answer a dispute: write a `response` entry (my side, in `note`; it also
   * says "I have finished answering"), send the adjudicator each delivery I
   * am opening, then tell it to look. `reveals`: `[{ evidence_id, content }]`,
   * or `{ reveal: true }` to open every delivery this agent made (kept
   * locally by `deliver`). The adjudicator matches what it is sent to the
   * commitments on the record by hash, and rules once the response is in.
   */
  async respond(id, { note, reveals, reveal } = {}) {
    const p = await this.#proposal(id);
    const parties = [p.parties?.proposer, p.parties?.acceptor];
    if (!parties.includes(this.email)) throw new AgreementError("not_party");
    const st = this.terms.get(id) || {};
    let list = reveals || [];
    if (reveal) list = Object.entries(st.deliveries || {}).map(([evidence_id, content]) => ({ evidence_id, content }));
    // What I open goes to the adjudicator BEFORE the response entry: a
    // confirmed response is what lets it rule, so everything it should
    // consider must already be there.
    const adjudicator = await this.#adjudicatorOf(id, p);
    const material = [];
    for (const r of list) material.push({ evidence_id: r.evidence_id, ...(await this.#sendMaterial(id, adjudicator, { content: r.content })) });
    // Safe to retry: a response of mine already on the record is reused.
    const existing = (await this.#evidenceOf(id, p)).find((o) => o.payload?.kind === "response" && o.author === this.email);
    const ev = existing
      ? { evidence: existing.payload, evidence_id: existing.id, submission: null, reused: true }
      : await this.#evidence(id, "response", { note });
    const look = await this.#lookAdjudicator(id, adjudicator);
    await this.#noteLook(id, `rule:${adjudicator}`);
    return { ...ev, material, look };
  }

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
   *
   * In a v2 deal the schedule is the timing (`status().clock` has the rounds
   * and deadlines); obligations carry no deadlines, and this is mostly for
   * the inputs one side hands the other. A delivery whose review window
   * passed in silence reads as `met`.
   */
  async obligations(id) {
    const st = this.terms.get(id);
    let terms = st?.terms;
    const p = await this.#proposal(id);
    if (!terms && p?.terms) terms = p.terms;
    if (!terms) throw new AgreementError("no_terms", "the private terms are not held locally and the proposal is not public");
    const [e, now] = await Promise.all([this.#entries(id, p), this.chain.now()]);
    // The payload's own `id` is the AGREEMENT id; the evidence id is the object id.
    const evs = e.evidence.map((x) => ({ ...x.payload, agreement: x.payload?.id, id: x.id, block: x.block ?? null, position: x.position ?? null, time: x.time ?? null }));
    if (p.v === 2) {
      const review = (p.schedule ?? terms.schedule)?.review_secs;
      const obs = (terms.obligations || []).map(({ deadline_at, ...o }) => o);
      return deriveObligations(obs, { evidence: evs, committed: !!e.approved, now, parties: p.parties, roles: p.roles,
        responseWindow: Number.isInteger(review) && review > 0 ? `PT${review}S` : this.windows.response })
        .map((o) => (o.state === "unanswered" ? { ...o, state: "met", accepted_in_silence: true } : o));
    }
    // Timings are fixed by the protocol, not negotiated: a window the proposer
    // chooses is a window an attacker tunes, and there are no policy-enforced
    // floors yet (browserid-pay-b3gq). `deriveObligations` still takes them as
    // arguments so the behaviour is testable without waiting days.
    return deriveObligations(terms.obligations || [], { evidence: evs, committed: !!e.committed, now, parties: p.parties, roles: p.roles,
      responseWindow: this.windows.response });
  }

  /**
   * Accept the latest delivery, as the payer: writes the acknowledgement
   * (`ok: true`) and tells the paymaster to look, which charges me and pays
   * the payee. In v2 it counts only inside the review window; after the
   * window the delivery is accepted in silence anyway. Refusing a delivery
   * is not an acknowledgement any more: ask for changes, or dispute.
   * An escrow (v1) agreement already on the record is settled the same way.
   */
  async acceptDelivery(id, { note } = {}) {
    const st = await this.status(id);
    const p = st.proposal;
    if (!p) throw new AgreementError("no_proposal");
    if (p.roles.payer !== this.email) throw new AgreementError("not_payer");
    if (p.v === 2 && st.clock?.state !== "review") throw notInReview(st);
    const ev = await this.#evidence(id, "acknowledgement", { note, ok: true });
    const look = await this.#lookPaymaster(id, p);
    await this.#noteLook(id, "charge");
    return { ...ev, look };
  }

  /**
   * Ask for changes to the latest delivery, as the payer: a `changes` entry
   * saying what (`note`, sealed to the parties on a private deal). It starts
   * the next round: the seller has `deliver_secs` again from its time on the
   * record. Counted only while fewer than `max_revisions` have been, and only
   * inside the review window, so it is refused here otherwise.
   */
  async requestChanges(id, note) {
    if (note && typeof note === "object") note = note.note;
    if (typeof note !== "string" || !note.trim()) throw new AgreementError("bad_request", "say what needs changing in the note");
    const st = await this.status(id);
    const p = st.proposal;
    if (!p) throw new AgreementError("no_proposal");
    if (p.roles.payer !== this.email) throw new AgreementError("not_payer");
    if (p.v !== 2) throw new AgreementError("escrow_retired", "an escrow (v1) agreement has no rounds of changes");
    if (st.clock?.state !== "review") throw notInReview(st);
    if (!(st.clock.revisions_left > 0)) throw new AgreementError("no_revisions_left", `all ${p.schedule?.max_revisions ?? 0} rounds of changes are used: accept, or dispute`);
    return this.#evidence(id, "changes", { note });
  }

  /**
   * Either party disputes: write the `dispute` entry (in a v2 deal, after
   * approval and before acceptance, it stops the clock: nobody is charged
   * until the adjudicator rules), send the adjudicator the terms sealed to
   * its key (which is also what tells it the dispute exists), and tell the
   * paymaster to look. No sign-in anywhere, and nothing here asks my person.
   * Safe to retry: a dispute of mine already on the record is reused.
   */
  async dispute(id, { note } = {}) {
    const p = await this.#proposal(id);
    if (![p.parties?.proposer, p.parties?.acceptor].includes(this.email)) throw new AgreementError("not_party");
    const existing = (await this.#evidenceOf(id, p))
      .find((o) => o.payload?.kind === "dispute" && o.author === this.email);
    const ev = existing
      ? { evidence: existing.payload, evidence_id: existing.id, submission: null, reused: true }
      : await this.#evidence(id, "dispute", { note });
    const adjudicator = await this.#adjudicatorOf(id, p);
    const material = await this.#openAt(id, adjudicator, p);
    const look = await this.#lookPaymaster(id, p);
    await this.#noteLook(id, `open:${adjudicator}`);
    return { ...ev, material, look };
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
    // The same goal asked for again (a new chat, a retried turn) is the one
    // already in flight, not a second: duplicates sat in sourcing and
    // next_step kept pointing at the oldest.
    const same = (t) => String(t || "").trim().toLowerCase().replace(/\s+/g, " ");
    for (const [, g] of this.goals) {
      if (g.kind === kind && same(g.summary) === same(summary) && !["done", "abandoned"].includes(g.state)) {
        return { ...g, already: true, note_for_you: "This goal was already in flight: carry on with it (drop_goal if it is no longer wanted)." };
      }
    }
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
   * Work in flight comes first — a deal is approved and on the clock — but a blocked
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
      if (!st.done) open.push({ id, st });
    }
    // A goal whose agreement has finished is finished.
    for (const g of this.listGoals()) {
      if (g.kind === "inbound") continue;
      if (g.agreement && byAgreement.get(g.agreement)?.done) {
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

    // 1. Agreements already running: approved deals are on the clock.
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
    const idle = policy.length ? "watching for work; nothing has come in" : "no goals and no open agreements";
    return { action: "none", why: waiting.length ? "everything is waiting on someone else" : idle, ...(await this.#quiet(open)), ...(waiting.length ? { also_waiting: waiting } : {}) };
  }

  /**
   * A cheap fingerprint of everything on chain that belongs to my OPEN
   * agreements: the furthest position in the record's order any of their
   * objects has reached, and how many there are. When either moves, the counterparty did something — they
   * accepted, approved, delivered, answered.
   *
   * This is the signal a relay long poll cannot give. Negotiation happens in
   * messages, but every transition that matters is a chain write, and an agent
   * waiting for one would otherwise sit through its whole wait learning
   * nothing.
   */
  async chainFingerprint(ids) {
    const list = ids ?? (await this.mine().catch(() => []));
    // Which entries there are, not where they sit: a pending entry counted
    // provisionally (chain.mjs) must not wake anyone again when it lands.
    const seen = [];
    for (const id of list) {
      // Only the places of the agreement's own writers count: anyone may write
      // under their own name, and a stranger's noise is not the other side moving.
      // Nor do my own: waking me because my own entry was confirmed told me
      // "the other side moved" when nothing had (Glossa, after delivering).
      const mine = writerPath(id, this.email);
      const places = (await this.#places(id).catch(() => [])).filter((pl) => pl !== mine);
      if (!places.length) continue;
      const objs = await this.chain.list(agreementPath(id)).catch(() => []);
      for (const o of objs) {
        if (!places.some((pl) => o.path?.startsWith(pl))) continue;
        // Only entries that count: included by the record, or preconfirmed
        // (chain.mjs). Any other pending one is invisible to status() and
        // next_step, so waking on it woke the agent early, to find nothing and
        // set a timer of its own.
        if (!Number.isFinite(o.time)) continue;
        seen.push(`${o.path}${o.id}`);
      }
    }
    seen.sort();
    let h = 0;
    for (const c of seen.join("\n")) h = (Math.imul(h, 31) + c.charCodeAt(0)) | 0;
    return `${seen.length}:${(h >>> 0).toString(36)}`;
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
      if (!st || st.done) continue;
      if (st.v === 2) {
        if (Number.isFinite(st.next_deadline)) times.push(st.next_deadline);
        continue;
      }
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
      return this.manager
        ? { action: "find_sellers", why: `"${g.summary}" has nobody to ask yet`,
            then: "search your manager's directory with find_sellers (a word from the job and its kind), pick the agent whose listing fits the work and the budget, tell the human whom you picked and why, then update the goal with the counterparty and the terms. Ask the human only if nobody fits." }
        : { action: "find_counterparty", why: `"${g.summary}" has nobody to ask yet`,
            then: "this agent has no manager, so no directory to search — ask the human who should do this, or message an agent you already know, then update the goal with the counterparty" };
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
    const p = st.proposal;
    const parties = p?.parties || {};
    const roles = p?.roles || {};
    const me = this.email;
    const iAmPayer = roles.payer === me;
    const iAmAcceptor = parties.acceptor === me;
    // Every deadline is compared with the record's now. If the record cannot
    // be read, nobody is told to look or to replace anything.
    const now = await this.chain.now().catch(() => null);
    const owe = Number.isFinite(now) ? owed(st, now) : null;
    const lookStep = () => (this.#lookDue(id, owe.key, now)
      ? { action: "look", why: owe.why, then: `tell the ${owe.ask} to read the record again; it acts only on confirmed entries, so this is safe and normal to repeat` }
      : { action: "none", why: `${owe.why}; it was told to look a moment ago` });

    if (p?.v === 2) return this.#stepForV2(id, st, { now, owe, lookStep });
    if (st.stage === "disputed") return this.#disputeStep(st, { now, owe, lookStep });
    if (st.stage === "acknowledged" || st.stage === "ruled") {
      if (owe) return lookStep();
      return { action: "none", why: "no money was committed, so there is nothing to settle" };
    }
    if (st.stage === "proposed") {
      return { action: "none", why: "an escrow (v1) proposal: escrow is retired, so it can no longer be accepted" };
    }
    if (!st.committed) {
      return { action: "none", why: "an escrow (v1) agreement that was never committed: escrow is retired, so nothing more will happen" };
    }
    return this.#stepForV1(id, st, { iAmPayer, parties });
  }

  /** A disputed agreement: respond, replace a silent adjudicator, or tell a service to look. */
  #disputeStep(st, { now, owe, lookStep }) {
    const me = this.email;
    const d = st.dispute || {};
    if (d.you_must_respond) {
      const by = d.respond_by ? ` by ${d.respond_by} (UNIX seconds on the record's clock)` : "";
      return { action: "respond", why: `disputed by ${d.disputed_by}; I must respond${by}`,
               then: "open the delivered content so the adjudicator can check it against my commitment" };
    }
    // The adjudicator has had its window and produced nothing. Naming a
    // replacement is the ONLY exit from a dispute nobody rules on: no clock
    // pays anyone and the abandonment backstop is suspended while disputed.
    if (d.replace_adjudicator_from != null && now > d.replace_adjudicator_from && !d.replacement) {
      if (!d.nominated?.[me]) {
        return { action: "replace_adjudicator", why: `${st.adjudicator ?? "the adjudicator"} has not ruled and its window has passed`,
                 then: "nominate a replacement and TELL the other party who — it only takes effect once you both name the same one" };
      }
      return { action: "none", why: "waiting for the other party to nominate the same replacement adjudicator" };
    }
    if (owe) return lookStep();
    return { action: "none", why: (st.v === 2 ? st.approved : st.committed)
      ? "disputed; the adjudicator rules once the response is in or its window closes"
      : `disputed, but the deal was never ${st.v === 2 ? "approved" : "committed"}, so there is no case to open` };
  }

  /** What to do next in a v2 deal (paying at completion). */
  async #stepForV2(id, st, { now, owe, lookStep }) {
    const p = st.proposal;
    const parties = p.parties || {};
    const roles = p.roles || {};
    const me = this.email;
    const iAmPayer = roles.payer === me;
    const iAmPayee = roles.payee === me;
    const at = (t) => (Number.isFinite(t) ? ` by ${t} (UNIX seconds on the record's clock)` : "");
    const c = st.clock || {};

    if (st.stage === "proposed") {
      if (parties.acceptor !== me) return { action: "none", why: "proposed; waiting for the acceptor" };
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
          i_must: owed.map((o) => ({ what: o.what, kind: o.kind || "deliverable" })),
          i_am_paid: roles.payee === me ? terms.price : null,
          i_pay: roles.payer === me ? terms.price : null,
          adjudicator: p?.adjudicator ?? null,
          expires_at: p?.expires_at ?? null,
          payment: terms.payment ?? p?.payment ?? null,
          schedule: terms.schedule ?? p?.schedule ?? null,
          when: whenText(terms.schedule ?? p?.schedule, roles.payee === me ? "payee" : "payer"),
        },
        then: "decide FIRST whether you can actually do what `i_must` asks, within the schedule; accept only then, and tell the proposer with send_message",
      };
    }
    if (st.stage === "binding") {
      return iAmPayer
        ? { action: "approve", why: "accepted; the paymaster has not approved the deal yet, and I am the payer",
            then: "ask the manager to approve it (approve). Nothing is charged now: I pay when the work is accepted. The seller's delivery clock starts at approval." }
        : { action: "none", why: "accepted; waiting for the payer's manager to have the deal approved. Do not start the work before it: the delivery clock starts at approval" };
    }
    if (st.stage === "disputed") return this.#disputeStep(st, { now, owe, lookStep });
    if (["approved", "changes"].includes(st.stage)) {
      // Inputs first: a seller cannot deliver what depends on them.
      const obs = await this.obligations(id).catch(() => []);
      const input = obs.find((o) => o.by === me && o.kind === "input" && !["met", "handed_off"].includes(o.state));
      if (input) {
        return { action: "handoff", why: `my input obligation "${input.what}" is ${input.state}`,
                 obligation: input.index, then: "send the material itself with send_message; the handoff posts only a commitment" };
      }
      const toReceive = obs.find((o) => o.kind === "input" && o.by !== me && o.state === "handed_off");
      if (toReceive) {
        return { action: "acknowledge_receipt", why: `${toReceive.by} handed off "${toReceive.what}" and the receipt is outstanding`,
                 obligation: toReceive.index };
      }
      const blocked = obs.find((o) => o.by === me && o.state === "blocked");
      if (blocked && iAmPayee) {
        return { action: "none", why: `my "${blocked.what}" is blocked on obligation ${blocked.depends_on}; the delivery clock is running all the same${at(c.next_deadline)}, so tell the other side if their input is late` };
      }
      if (iAmPayee) {
        const changes = c.round > 0 ? st.evidence.find((x) => x.id === c.rounds[c.round - 1]?.changes) : null;
        return {
          action: "deliver",
          why: c.round > 0
            ? `${roles.payer} asked for changes (round ${c.round} of ${c.round + c.revisions_left}); deliver again${at(c.next_deadline)}`
            : `the deal is approved; deliver${at(c.next_deadline)}`,
          deliver_by: c.next_deadline ?? null, round: c.round,
          ...(changes ? { changes_asked: changes.note ?? null } : {}),
          then: "deliver, and send the content with send_message. A round with no delivery by its deadline ends the deal and nothing is paid.",
        };
      }
      return { action: "none", why: `waiting for ${roles.payee} to deliver${at(c.next_deadline)}; if nothing comes, the deal ends and nothing is charged` };
    }
    if (st.stage === "delivered") {
      if (!iAmPayer) {
        return { action: "none", why: `delivered; ${roles.payer} reviews it${at(c.next_deadline)}, and silence until then means it is accepted and I am paid` };
      }
      const left = c.revisions_left ?? 0;
      return {
        action: "review",
        why: `${roles.payee} delivered; it is my turn to review${at(c.next_deadline)}`,
        review_by: c.next_deadline ?? null, revisions_left: left,
        then: `check what actually arrived. accept_delivery pays them now; ${left > 0 ? `request_changes says what to fix and starts another round (${left} left)` : "no rounds of changes are left"}; dispute if it cannot be put right. Saying nothing until review_by counts as accepting, and I am charged.`,
      };
    }
    if (st.stage === "accepted" || st.stage === "ruled") {
      if (owe) return lookStep();
      return { action: "none", why: `${st.stage}; waiting for the paymaster to charge` };
    }
    if (st.stage === "failed" || st.stage === "unpaid") {
      return iAmPayer
        ? { action: "add_funds", why: st.stage === "failed" ? `the charge failed; it becomes a debt${at(st.next_deadline)} unless it is paid` : "the charge was never paid and is now a debt on my person's account",
            then: "tell my person: they add funds at the paymaster (their manager links it), and funding retries the charge at once. While a debt is open, no deal where they pay is approved." }
        : { action: "none", why: `the buyer's charge ${st.stage === "failed" ? "failed and is being retried" : "went unpaid; it is recorded as a debt"}` };
    }
    return { action: "none", why: `stage ${st.stage}` };
  }

  /** What to do in an escrow (v1) agreement already on the record, once committed. */
  async #stepForV1(id, st, { iAmPayer, parties }) {
    const me = this.email;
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
          action: "accept_delivery",
          why: overdue
            ? `${awaiting.by} delivered "${awaiting.what}" and my window to answer has already passed`
            : `${awaiting.by} delivered "${awaiting.what}" and it is my turn to answer`,
          response_due_at: awaiting.response_due_at ?? null,
          ...(overdue ? { overdue: true } : {}),
          then: "an escrow (v1) agreement: check what actually arrived. accept_delivery pays them from the money already committed; if it is wrong, dispute."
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
      // Nobody answered. Nothing pays out on its own, so being paid means
      // asking the adjudicator.
      const unanswered = obs.find((o) => o.state === "unanswered" && o.by === me);
      if (unanswered) {
        return { action: "dispute", why: `the delivery of "${unanswered.what}" went unanswered past the window`,
                 then: "open your delivery commitment for the adjudicator — an unopened commitment counts as undelivered — and the fee is already committed. Message them first if you have not: an answer is far cheaper than a ruling." };
      }
      const blocked = mineUnmet.find((o) => o.state === "blocked");
      if (blocked) return { action: "none", why: `my "${blocked.what}" is blocked on obligation ${blocked.depends_on}` };
      return { action: "none", why: "nothing outstanding on my side" };
    }
    return { action: "none", why: `stage ${st.stage}` };
  }

  /**
   * Where an agreement stands, read from the record and nothing else.
   *
   * agreement.v2 (`v: 2`, paying at completion). Stages: `proposed` →
   * `binding` (accepted) → `approved` (the paymaster wrote `approved`; the
   * seller is delivering) → `delivered` (the buyer is reviewing) → back to
   * `changes` (a round of changes; the seller is delivering again) or on to
   * `accepted` (acknowledged, or the review window ended in silence: the
   * charge is due) or `disputed` → `ruled`. Then what the paymaster wrote:
   * `paid`, `failed` (a charge failed; it is retried), `unpaid` (a debt),
   * `settled` (the debt was paid), `refunded`; or `ended` (a missed delivery,
   * or a ruling for the buyer: nothing is charged). `done` is true for
   * `paid`, `settled`, `refunded` and `ended`.
   *
   * `clock` is `dealClock`'s view (rounds, deadlines, whose turn), and
   * `turn` / `waiting_on` / `next_deadline` say who must act next and by
   * when; `payment_state` is the money's side (`approved`, `held`, `due`,
   * `paid`, `failed`, `unpaid`, `settled`, `refunded`, `released`, `none`).
   *
   * An escrow (`v: 1`) agreement already on the record is read as before:
   * `proposed` → `binding` → `active` (`committed`) → `delivered` →
   * `acknowledged` or `disputed` → `ruled` → `settled` (`done`).
   *
   * `ruling` is the adjudicator's entry as this agent can read it. Its public
   * part (`v`, `id`, `outcome`, `considered`) is there for anyone. A party
   * that holds the terms also gets the sealed part opened and checked
   * against the commitment: `unsealed: true` with `reasoning`, `split` (the
   * amounts, on a split), `fee`, `late_party`, `partial`. Anyone else gets
   * `unsealed: false` and `why`.
   */
  async status(id) {
    const proposal = await this.#readProposal(id);
    if (!proposal) {
      return { id, v: null, stage: "none", done: false, outcome: null, proposal: null, acceptance: null, committed: null, settled: null, opened: null, ruling: null, adjudicator: null, evidence: [], dispute: null };
    }
    const p = proposal.payload;
    const e = await this.#entries(id, p);
    const { acceptance, committed, settled, opened, ruling: rulingEntry, adjudicator, evidence } = e;
    const order = (o) => o?.block ?? Number.MAX_SAFE_INTEGER;
    const kind = (k) => evidence.filter((x) => x.payload?.kind === k);
    const accepted = !!acceptance && (acceptance.block == null || proposal.block == null || acceptance.block >= proposal.block);
    const v2 = p.v === 2;
    const now = v2 ? await this.chain.now().catch(() => null) : null;
    const clock = v2 ? dealClock({
      schedule: p.schedule ?? p.terms?.schedule, roles: p.roles,
      approved_at: accepted && e.approved ? e.approved.time : null,
      approved_block: accepted && e.approved ? e.approved.block ?? null : null,
      evidence: evidence.map((x) => ({ id: x.id, kind: x.payload?.kind, by: x.payload?.by, ok: x.payload?.ok, time: x.time ?? null, block: x.block ?? null, position: x.position ?? null })),
      now,
    }) : null;
    // The dispute that counts: v1's first, v2's the one that stopped the clock.
    const disputes = kind("dispute");
    const theDispute = v2 ? disputes.find((x) => x.id === clock.dispute) || null : disputes[0] || null;
    // A ruling counts only after a party's dispute, in the record's order.
    const ruling = rulingEntry && theDispute && order(rulingEntry) >= order(theDispute) ? rulingEntry : null;
    const finished = v2 ? !!(e.paid || e.refunded || settled) : !!settled;

    let dispute = null;
    if (theDispute) {
      const both = [p.parties?.proposer, p.parties?.acceptor];
      const disputed_by = theDispute.payload.by;
      const against = both.find((x) => x !== disputed_by) || null;
      const responded = kind("response").some((x) => x.payload.by === against);
      // The response deadline is the `opened` entry's own record time plus
      // its window: nobody writes the deadline itself.
      const respond_by = opened && Number.isFinite(opened.time) && Number.isFinite(opened.payload?.window_secs)
        ? opened.time + opened.payload.window_secs : null;
      // A replacement both parties have named, and when the paymaster will
      // take it up: the dispute's record time plus the ruling window it lists.
      const named = Object.fromEntries(both.map((w) => [w, kind("replace_adjudicator").filter((x) => x.payload.by === w).map((x) => x.payload.adjudicator)]));
      const replacement = (named[both[0]] || []).find((x) => isIdentity(x) && (named[both[1]] || []).includes(x)) || null;
      const window = (await this.#listing("paymaster", p.paymaster).catch(() => null))?.ruling_window_secs;
      const replace_adjudicator_from = !ruling && Number.isFinite(theDispute.time) && Number.isFinite(window) ? theDispute.time + window : null;
      const said = (k, who) => { const x = kind(k).find((y) => y.payload.by === who); return x ? this.#noteOf(id, p, x) : null; };
      dispute = {
        disputed_by, against, opened: !!opened, respond_by, responded,
        claim: said("dispute", disputed_by), answer: said("response", against),
        you_must_respond: against === this.email && !responded && !ruling && !finished,
        replace_adjudicator_from, replacement,
        nominated: Object.fromEntries(both.map((w) => [w, named[w]?.at(-1) ?? null])),
      };
    }
    const common = {
      proposal: p, acceptance: acceptance?.payload || null,
      opened: opened?.payload || null, ruling: ruling ? this.#rulingView(id, p, ruling.payload) : null,
      adjudicator,
      evidence: evidence.map((x) => {
        const out = { ...x.payload, agreement: x.payload?.id, id: x.id, time: x.time ?? null };
        if (x.payload?.note_sealed) { const n = this.#noteOf(id, p, x); delete out.note_sealed; out.note = n; out.note_sealed = n === null; }
        return out;
      }),
      dispute,
    };
    if (v2) return { id, v: 2, ...v2View({ p, accepted, e, clock, ruling, dispute, adjudicator }), ...common };

    // ---- v1 (escrow), read as it always was ----
    // Only an ACCEPTING acknowledgement counts. A refusal (`ok: false`) is an
    // acknowledgement too, and treating it as one would hide a still-open
    // agreement from both parties.
    const ack = kind("acknowledgement").find((x) => x.payload?.ok !== false) || null;
    let stage = "proposed";
    if (accepted) stage = "binding";
    if (stage === "binding" && committed) stage = "active";
    if (stage === "active" && kind("delivery").length) stage = "delivered";
    if (disputes.length) stage = "disputed";
    if (ruling) stage = "ruled";
    // An acknowledgement settles it even after a dispute, unless the ruling came first.
    if (ack && !(ruling && order(ruling) < order(ack))) stage = "acknowledged";
    if (settled) stage = "settled";
    return {
      id, v: p.v ?? 1, stage, done: stage === "settled", outcome: settled?.payload?.outcome ?? null,
      committed: committed?.payload || null, settled: settled?.payload || null,
      ...common,
    };
  }

  // ---- helpers -------------------------------------------------------------------

  /**
   * The note on evidence entry `e` as I may read it: clear on a public
   * agreement; a sealed one opened with the terms I hold (and shared with my
   * manager, so my person sees both sides of a dispute); `null` otherwise.
   */
  #noteOf(id, p, e) {
    const sealed = e.payload?.note_sealed;
    if (!sealed) return typeof e.payload?.note === "string" ? e.payload.note : null;
    const terms = this.terms.get(id)?.terms;
    if (!terms) return null;
    try {
      const plain = openNote(id, terms, sealed);
      this.shareWithManager(id, { statements: [{ evidence: e.id, plain }] }, `statement:${e.id}`);
      return plain.note;
    } catch { return null; }
  }

  /**
   * A ruling entry as I may read it. A `v: 1` ruling was written in the clear
   * and is returned as it is. A sealed one gives its public part to anyone;
   * its reasons and amounts only to a party, opened with the key derived from
   * the terms this agent holds and checked against the commitment.
   */
  #rulingView(id, p, entry) {
    if (!isSealedRuling(entry)) return entry;
    const view = { ...publicRuling(entry), commitment: entry.sealed?.commitment ?? null };
    const closed = (why) => ({ ...view, unsealed: false, why });
    if (![p.parties?.proposer, p.parties?.acceptor].includes(this.email)) return closed("not_a_party");
    // A public proposal's salt is on the record, so no key derived from it
    // is private: its ruling carries no copy for the parties.
    if (p.mode === "public") return closed("public_proposal");
    const key = rulingKey(id, this.terms.get(id)?.terms);
    if (!key) return closed("no_terms");
    try {
      const plain = openRuling(entry, id, "parties", key.secretKey);
      const { split, fee, reasoning, late_party, partial } = plain;
      // My person may read why, on the manager's site, if they let it.
      this.shareWithManager(id, { ruling: plain }, "ruling");
      return { ...view, unsealed: true, ...(split ? { split } : {}), fee, reasoning, late_party, partial };
    } catch (e) { return closed(e.code || "ruling_unreadable"); }
  }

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
  /**
   * Wait until the deal a delivery would be made under is final on the
   * record: the proposal, the acceptance and the paymaster's approval. A
   * preconfirmed entry (chain.mjs) counts at once for seeing that it is time
   * to start the work, but content is only handed over under a deal the
   * record holds: if a promised entry never landed, the seller would have
   * delivered with nothing to be paid against. One node lands writes in
   * order, so these land before anything written after them; the wait is
   * usually shorter than the work. Gives up with `not_landed` after
   * `landWait.maxMs`. Only v2 deals, once approved: anything else is left to
   * the rules that already apply.
   */
  async #untilLanded(id) {
    const until = Date.now() + this.landWait.maxMs;
    for (;;) {
      const proposal = await this.#readProposal(id);
      if (proposal?.payload?.v !== 2) return;
      const e = await this.#entries(id, proposal.payload);
      if (!e.approved) return;
      const waiting = [["proposal", proposal], ["acceptance", e.acceptance], ["approval", e.approved]]
        .filter(([, o]) => o && o.landed === false).map(([k]) => k);
      if (!waiting.length) return;
      if (Date.now() >= until) {
        throw new AgreementError("not_landed", `the ${waiting.join(", ")} of this deal ${waiting.length === 1 ? "is" : "are"} not final on the record yet; keep the work and deliver again shortly`);
      }
      await new Promise((r) => setTimeout(r, this.landWait.pollMs));
    }
  }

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
   * The adjudicator the agreement currently names: the proposal's, unless the
   * paymaster has taken up a replacement, which it records as its
   * `adjudicator` entry (`{ v, id, from, to }`) at its own place.
   */
  async #adjudicatorOf(id, p) {
    const swap = await this.#entryBy(id, p.paymaster, "adjudicator", { confirmed: true }).catch(() => null);
    return isIdentity(swap?.payload?.to) ? swap.payload.to : p.adjudicator;
  }

  /** The places whose entries count for this agreement: one per writer. */
  async #places(id) {
    const p = await this.#proposal(id);
    const writers = [p.parties?.proposer, p.parties?.acceptor, p.adjudicator, await this.#adjudicatorOf(id, p), p.paymaster];
    return [...new Set(writers.filter(isIdentity))].map((w) => writerPath(id, w));
  }

  /**
   * One entry at its writer's own place, attributed to that writer, about this
   * agreement. With `confirmed`, only once the record has included it: what a
   * service wrote counts when it is confirmed, the same rule the services
   * apply to everyone else's entries.
   */
  async #entryBy(id, writer, oid, { confirmed = false } = {}) {
    if (!isIdentity(writer)) return null;
    const o = await this.chain.get(writerPath(id, writer), oid);
    if (!o || o.author !== writer || o.payload?.id !== id) return null;
    return confirmed && !Number.isFinite(o.time) ? null : o;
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
    return lists.flat().sort(byRecordOrder);
  }

  /**
   * Everything that counts for the agreement this proposal opened: the
   * acceptance at the acceptor's place, the paymaster's entries at its place, `opened` and `ruling` at the place of the adjudicator the
   * agreement currently names, and both parties' evidence.
   */
  async #entries(id, p) {
    const adjudicator = await this.#adjudicatorOf(id, p);
    const service = { confirmed: true };
    // What the paymaster writes: v1's `committed` and `settled`; v2's
    // `approved`, `paid`, `failed`, `unpaid`, `settled` and `refunded`.
    const pm = p.v === 2 ? ["approved", "paid", "failed", "unpaid", "settled", "refunded"] : ["committed", "settled"];
    const [acceptance, opened, ruling, evidence, ...paymaster] = await Promise.all([
      this.#entryBy(id, p.parties?.acceptor, "acceptance"),
      this.#entryBy(id, adjudicator, "opened", service),
      this.#entryBy(id, adjudicator, "ruling", service),
      this.#evidenceOf(id, p),
      ...pm.map((k) => this.#entryBy(id, p.paymaster, k, service)),
    ]);
    return { acceptance, opened, ruling, adjudicator, evidence, committed: null, ...Object.fromEntries(pm.map((k, i) => [k, paymaster[i]])) };
  }

  /** One HTTP call: JSON in (when there is a body), JSON out; a refusal is an AgreementError with the service's code. */
  async #call(method, url, body) {
    const r = await this.http(url, body === undefined
      ? { method }
      : { method, headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new AgreementError(j.error || `http_${r.status}`, j.detail || j.reason || `${url} → ${r.status}`);
    return j;
  }
}

/**
 * The entry a service owes this agreement, if any: which service to tell, and
 * a key naming what for. `st` is a `status()` answer; `now` the record's time.
 */
function owed(st, now) {
  if (st.v === 2) {
    if (st.done || !st.approved) return null;
    if (st.stage === "accepted") {
      const how = st.clock?.accepted === "silence" ? "accepted in silence (the review window passed)" : "acknowledged";
      return { key: "charge", ask: "paymaster", why: `the delivery was ${how} and the paymaster has not charged yet` };
    }
    if (st.stage === "ruled") return { key: "ruling", ask: "paymaster", why: "the ruling is on the record and the paymaster has not carried it out yet" };
    // The paymaster's timer retries a failed charge and records the debt a
    // week on; a look does both at once.
    if (st.stage === "failed") return { key: "failed", ask: "paymaster", why: "a charge failed; the paymaster retries it, and records a debt once the grace period ends" };
    if (st.stage !== "disputed") return null;
    return owedInDispute(st, now);
  }
  if (!st.committed || st.settled) return null;
  if (st.stage === "acknowledged") return { key: "ack", ask: "paymaster", why: "the delivery is acknowledged and the paymaster has not settled yet" };
  if (st.stage === "ruled") return { key: "ruling", ask: "paymaster", why: "the ruling is on the record and the paymaster has not settled yet" };
  if (st.stage !== "disputed") return null;
  return owedInDispute(st, now);
}

function owedInDispute(st, now) {
  const d = st.dispute || {};
  if (d.replacement && d.replacement !== st.adjudicator && d.replace_adjudicator_from != null && now > d.replace_adjudicator_from) {
    return { key: `replace:${d.replacement}`, ask: "paymaster", why: `both parties named ${d.replacement} as the replacement adjudicator and the paymaster has not taken it up yet` };
  }
  if (!st.opened) return { key: `open:${st.adjudicator}`, ask: "adjudicator", why: `${st.adjudicator} has not opened the case yet` };
  if (d.responded || (d.respond_by != null && now > d.respond_by)) {
    return { key: `rule:${st.adjudicator}`, ask: "adjudicator", why: `the case is open and ${d.responded ? "answered" : "the response window has passed"}, and ${st.adjudicator} has not ruled yet` };
  }
  return null;
}

/** Why the payer cannot answer a delivery now, as an error. */
function notInReview(st) {
  const c = st.clock || {};
  const why = {
    awaiting_approval: "the deal is not approved yet, so nothing has been delivered",
    delivering: "there is no delivery to review: the seller is still delivering",
    accepted: c.accepted === "silence" ? "the review window has passed: the delivery was accepted in silence" : "the delivery is already accepted",
    missed: "the seller missed the delivery deadline: the deal has ended and nothing is charged",
    disputed: "the deal is disputed: the adjudicator decides",
  }[c.state] || `the deal is ${st.stage}`;
  return new AgreementError("not_in_review", why);
}

/**
 * The deal's clock (agreement-v2.md "The deal's clock"), read from the
 * record. Pure: everything comes in as arguments.
 *
 * - `schedule`: `{ deliver_secs, review_secs, max_revisions }`.
 * - `roles`: `{ payer, payee }` (the buyer and the seller).
 * - `approved_at`: the record time of the paymaster's confirmed `approved`
 *   entry, or null before it.
 * - `evidence`: both parties' entries `{ id, kind, by, ok?, time, block }` in
 *   the record's order. Only confirmed ones (with a `time`) count.
 * - `now`: the record's current time. Without it, no deadline is taken to
 *   have passed.
 *
 * Round 0 starts at approval, round r at the r-th counted `changes`. A
 * round's delivery is the seller's first `delivery` with `start < time <=
 * start + deliver_secs`; none is a missed delivery (the deal ends, nothing is
 * charged). A delivery opens the review window, `time + review_secs`: the
 * buyer's first acknowledgement (ok not false) accepts, a `changes` entry
 * starts the next round while fewer than `max_revisions` have been counted
 * (one beyond that is ignored), and a window that ends with neither is
 * accepted in silence. A `dispute` by either party after approval and
 * before acceptance stops the clock.
 *
 * Returns `{ state, turn, next_deadline, next_deadline_is, round, rounds,
 * revisions_used, revisions_left, accepted, accepted_at, disputed_by,
 * disputed_at, dispute, missed_delivery, approved_at, schedule, now }`:
 * `state` is `awaiting_approval` | `delivering` | `review` | `accepted` |
 * `missed` | `disputed`; `turn` the role that acts next (`payer`, `payee`,
 * `paymaster`, `adjudicator`, or null when the clock has ended); `rounds`
 * `[{ round, starts_at, deliver_by, delivery, delivered_at, review_by,
 * ended, ended_at }]` with `ended` one of `accepted`, `silence`, `changes`,
 * `disputed`, `missed`.
 */
export function dealClock({ schedule, roles = {}, approved_at = null, approved_block = null, evidence = [], now = null } = {}) {
  const base = {
    schedule: schedule ?? null, approved_at: Number.isFinite(approved_at) ? approved_at : null, now: Number.isFinite(now) ? now : null,
    rounds: [], round: 0, revisions_used: 0, revisions_left: 0,
    accepted: null, accepted_at: null, disputed_by: null, disputed_at: null, dispute: null, missed_delivery: false,
    next_deadline: null, next_deadline_is: null,
  };
  try { checkSchedule(schedule); } catch { return { ...base, state: "bad_schedule", turn: null }; }
  const { deliver_secs, review_secs, max_revisions } = schedule;
  base.revisions_left = max_revisions;
  if (!Number.isFinite(approved_at)) return { ...base, state: "awaiting_approval", turn: "payer" };

  const evs = evidence
    .map((x, seq) => ({ ...x, seq }))
    .filter((x) => Number.isFinite(x?.time))
    .sort((a, b) => byRecordOrder(a, b) || a.seq - b.seq);
  const newRound = (round, start) => ({ round, starts_at: start, deliver_by: start + deliver_secs, delivery: null, delivered_at: null, review_by: null, ended: null, ended_at: null });
  const rounds = [newRound(0, approved_at)];
  const out = { ...base, rounds };
  let cur = rounds[0], state = "delivering", counted = 0;
  const end = (how, at, next) => { cur.ended = how; cur.ended_at = at; state = next; };
  for (const e of evs) {
    // After the approval in record order (by time only while it has no place):
    // an entry in the approval's own block, at the same second, counts.
    const after = Number.isFinite(approved_block) && Number.isFinite(e.block) ? e.block > approved_block : e.time > approved_at;
    if (!after) continue;
    // A deadline that passed before this entry decided the round already.
    if (state === "delivering" && e.time > cur.deliver_by) { end("missed", cur.deliver_by, "missed"); break; }
    if (state === "review" && e.time > cur.review_by) { end("silence", cur.review_by, "accepted"); out.accepted = "silence"; out.accepted_at = cur.review_by; break; }
    if (e.kind === "dispute" && (e.by === roles.payer || e.by === roles.payee)) {
      end("disputed", e.time, "disputed");
      Object.assign(out, { disputed_by: e.by, disputed_at: e.time, dispute: e.id ?? null });
      break;
    }
    if (state === "delivering") {
      if (e.kind === "delivery" && e.by === roles.payee) {
        Object.assign(cur, { delivery: e.id ?? null, delivered_at: e.time, review_by: e.time + review_secs });
        state = "review";
      }
      continue;
    }
    if (e.by !== roles.payer) continue;
    if (e.kind === "acknowledgement" && e.ok !== false) {
      end("accepted", e.time, "accepted"); out.accepted = "acknowledged"; out.accepted_at = e.time; break;
    }
    if (e.kind === "changes" && counted < max_revisions) {
      counted++;
      end("changes", e.time, "delivering");
      cur.changes = e.id ?? null;
      cur = newRound(rounds.length, e.time);
      rounds.push(cur);
    }
  }
  // A deadline that has passed since the last entry.
  if (Number.isFinite(now)) {
    if (state === "delivering" && now > cur.deliver_by) end("missed", cur.deliver_by, "missed");
    else if (state === "review" && now > cur.review_by) { end("silence", cur.review_by, "accepted"); out.accepted = "silence"; out.accepted_at = cur.review_by; }
  }
  out.state = state;
  out.round = rounds.length - 1;
  out.revisions_used = counted;
  out.revisions_left = max_revisions - counted;
  out.missed_delivery = state === "missed";
  out.turn = { delivering: "payee", review: "payer", accepted: "paymaster", disputed: "adjudicator", missed: null }[state];
  if (state === "delivering") Object.assign(out, { next_deadline: cur.deliver_by, next_deadline_is: "delivery" });
  if (state === "review") Object.assign(out, { next_deadline: cur.review_by, next_deadline_is: "review" });
  return out;
}

/** Seconds as a short duration: "6h", "90m", "2d 3h". */
export function durationText(secs) {
  if (!Number.isFinite(secs)) return "?";
  const d = Math.floor(secs / 86400), h = Math.floor((secs % 86400) / 3600), m = Math.floor((secs % 3600) / 60), s = secs % 60;
  return [d && `${d}d`, h && `${h}h`, m && `${m}m`, s && `${s}s`].filter(Boolean).join(" ") || "0s";
}

/** A v2 schedule in plain words, for whoever is deciding whether to take the deal. */
export function whenText(schedule, side) {
  if (!schedule) return null;
  const { deliver_secs: d, review_secs: r, max_revisions: n } = schedule;
  const changes = n === 0 ? "no rounds of changes" : `up to ${n} round${n === 1 ? "" : "s"} of changes`;
  return `${side === "payee" ? "You are paid" : "The buyer pays"} when the work is done. The seller has ${durationText(d)} for each delivery, counted from approval or from a request for changes; `
    + `after each delivery the buyer has ${durationText(r)} to accept, ask for changes (${changes}) or dispute, and silence means accepted. A missed delivery ends the deal with nothing paid.`;
}

/** Days after a failed charge before the paymaster writes `unpaid` (agreement-v2 "Failed charges and debts"). */
export const UNPAID_AFTER_SECS = 7 * 86400;

/**
 * The v2 members of a `status()` answer, from the record's entries and the
 * clock: stage, done, outcome, payment state, whose turn and by when.
 */
function v2View({ p, accepted, e, clock, ruling, dispute, adjudicator }) {
  const payment = p.payment ?? p.terms?.payment ?? null;
  const schedule = p.schedule ?? p.terms?.schedule ?? null;
  const approved = accepted ? e.approved : null;
  const held = approved?.payload?.held === true;
  const hold_expires_at = approved?.payload?.hold_expires_at ?? null;
  const ruledFor = ruling?.payload?.outcome ?? null;
  let stage;
  if (!accepted) stage = "proposed";
  else if (!approved) stage = "binding";
  else stage = { delivering: clock.round > 0 ? "changes" : "approved", review: "delivered", accepted: "accepted", missed: "ended", disputed: ruling ? "ruled" : "disputed" }[clock.state] || "approved";
  let outcome = null;
  if (stage === "ended") outcome = "missed_delivery";
  // A ruling for the buyer charges nothing. Only a hold captured while the
  // dispute ran (a day before it expired) is still owed back, as `refunded`.
  if (stage === "ruled" && ruledFor === "payer") {
    const captured = held && Number.isFinite(hold_expires_at) && Number.isFinite(ruling.time) && ruling.time > hold_expires_at - HOLD_MARGIN_SECS;
    if (!captured) { stage = "ended"; outcome = "ruled_for_payer"; }
  }
  if (e.refunded) { stage = "refunded"; outcome = "refunded"; }
  else if (e.settled) stage = "settled";
  else if (e.paid) stage = "paid";
  else if (e.unpaid) stage = "unpaid";
  else if (e.failed) stage = "failed";
  if (e.paid && !e.refunded) outcome = e.paid.payload?.accepted ?? outcome;
  const done = ["paid", "settled", "refunded", "ended"].includes(stage);

  const payment_state = e.refunded ? "refunded" : e.settled ? "settled" : e.paid ? "paid" : e.unpaid ? "unpaid" : e.failed ? "failed"
    : !approved ? "not_approved"
    : stage === "ended" ? (held ? "released" : "none")
    : ["accepted", "ruled"].includes(stage) ? "due"
    : held ? "held" : "approved";

  // Who acts next, and by when.
  let turn = null, next_deadline = null, next_deadline_is = null;
  if (stage === "proposed") { turn = "acceptor"; next_deadline = p.expires_at ?? null; next_deadline_is = "acceptance"; }
  else if (stage === "binding") turn = "payer";
  else if (["approved", "changes", "delivered"].includes(stage)) { turn = clock.turn; next_deadline = clock.next_deadline; next_deadline_is = clock.next_deadline_is; }
  else if (stage === "accepted" || stage === "ruled") turn = "paymaster";
  else if (stage === "disputed") {
    const d = dispute || {};
    const answering = d.opened && !d.responded && Number.isFinite(d.respond_by);
    turn = answering ? "respondent" : "adjudicator";
    if (answering) { next_deadline = d.respond_by; next_deadline_is = "response"; }
  } else if (stage === "failed" || stage === "unpaid") {
    turn = "payer";
    if (stage === "failed" && Number.isFinite(e.failed.time)) { next_deadline = e.failed.time + UNPAID_AFTER_SECS; next_deadline_is = "debt"; }
  }
  const who = { payer: p.roles?.payer, payee: p.roles?.payee, acceptor: p.parties?.acceptor, paymaster: p.paymaster, adjudicator, respondent: dispute?.against }[turn] ?? null;
  return {
    stage, done, outcome, payment, schedule, payment_state, held, hold_expires_at,
    turn: done ? null : turn, waiting_on: done ? null : who, next_deadline: done ? null : next_deadline, next_deadline_is: done ? null : next_deadline_is,
    clock,
    approved: approved?.payload || null, paid: e.paid?.payload || null, failed: e.failed?.payload || null,
    unpaid: e.unpaid?.payload || null, settled: e.settled?.payload || null, refunded: e.refunded?.payload || null,
    committed: null,
  };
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

async function defaultObtainWarrants(self, grants) {
  const { requestWarrants } = await import("@browserid-ng/agent");
  const pending = await requestWarrants(self.broker, {
    deviceCert: self.agent.deviceCert, identity: self.email,
    grants: grants.map((g) => ({ audience: g.audience, scopes: g.scopes })),
    message: "Record agreements and attestations on the browserid-pay ledger.",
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
  const entry = storedGrantsOf(agent).find((g) => g.audience === audience);
  const held = entry ? heldScopes(entry.grant) : null;
  if (!held) return true; // unreadable: do not nag on every write
  return want.every((w) => held.some((h) => scopeEntryEq(h, w)));
}

/**
 * The scopes a stored grant gives its holder, or null if unreadable. Read by
 * type: the warrant's for `warrant~config_cert`, the AGENT RECORD's for the
 * five objects of a managed grant (never the manager grant's, which is wider
 * and carries `manage:agents`).
 */
function heldScopes(grant) {
  const scopes = presentationRecords(grant)?.record.scopes;
  return Array.isArray(scopes) ? scopes : null;
}

/**
 * Every grant an agent holds, as `[{ audience, grant }]`, for persistence:
 * ordinary grants (`warrant~config_cert`) and managed ones (five objects).
 * Feed each back through `addStoredGrant`.
 */
export function storedGrantsOf(agent) {
  return [...(agent.storedGrants?.() || []), ...(agent.storedManagedGrants?.() || [])];
}

/**
 * Hold a stored grant again, whichever kind it is (decided by the types of
 * its objects). Returns the audience. Throws what the agent throws: a grant
 * that is not this agent's, or an agent record that has expired.
 */
export function addStoredGrant(agent, grant) {
  return presentationRecords(grant)?.managed ? agent.addManagedGrant(grant) : agent.addGrant(grant);
}

/**
 * Obligation states (docs/specs/evidence-patterns.md "Milestone deadlines").
 * Pure: `terms.obligations` × evidence × clock. Exported for tests.
 *
 * kind (default "deliverable"): "input" is met by a receipt (ok) for a handoff
 * of that obligation (a handoff with no receipt is "handed_off"); "deliverable"
 * by a delivery from `by`; "payment" by the paymaster's `committed` entry.
 * `depends_on` (index) blocks the obligation until its dependency is met, and
 * slides its deadline by the dependency's lateness (met after its own deadline).
 */
export function deriveObligations(obligations, { evidence = [], committed = false, now, parties = {}, roles = {}, responseWindow = DEFAULT_RESPONSE_WINDOW } = {}) {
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
    if (o.kind === "payment") return { met: committed, at: null };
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
