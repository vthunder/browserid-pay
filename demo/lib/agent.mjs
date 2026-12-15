// An agent for the local demo: the real `@browserid-ng/agent` DeviceAgent
// (mints access certs, builds presentations, signs envelopes) holding a
// credential the demo IdP issued. The person's consent card is replaced by
// `demo-idp`'s `/demo/grant`, which signs the warrant as the grantor.
//
// The agent is a MANAGED agent: its person grants the manager, not the agent
// (`grantToManager`), and the agent holds what the manager hands it
// (`connectTo`): five objects per audience, presented as seven.
import { DeviceAgent } from "@browserid-ng/agent";

async function postJson(url, body) {
  const r = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(`${url} → ${r.status}: ${j.error || JSON.stringify(j)}`);
  return j;
}

export class DemoAgent {
  /**
   * An agent acting for a person: the agent identity is `<local>+agent@<domain>`
   * and the person is the grantor at the root of the chain it writes on, so
   * the record says whose agent wrote each entry. The agent holds nothing at
   * the paymaster: the person's account is reached through the manager.
   * @param {string} idp demo-idp origin; @param {string} human the human's identity
   */
  static async create(idp, human) {
    const [local, domain] = human.split("@");
    const email = `${local}+agent@${domain}`;
    const mkAgent = async (identity) => {
      const cred = await postJson(`${idp}/demo/credential`, { identity });
      return new DeviceAgent({ device_key: cred.device_key, agent_device_cert: cred.agent_device_cert, idp: cred.idp, identity });
    };
    return new DemoAgent(idp, await mkAgent(email), await mkAgent(human), human);
  }

  constructor(idp, agent, humanAgent, human) {
    this.idp = idp;
    this.agent = agent;          // the delegated agent (parties, chain writes)
    this.humanAgent = humanAgent; // the human's own device (ledger sign-in)
    this.human = human;
    this.asked = []; // every grant the human would have been shown
    this.cards = []; // one entry per consent card (bundled grants)
  }

  get email() { return this.agent.email; }

  /**
   * One grant: "the person approves" = the demo IdP signs with the person as
   * grantor. With `self`, the agent is signing in as itself (to its manager):
   * the grantor is the agent's own identity and the person is shown nothing.
   */
  obtain = async (audience, scopes, { self = false } = {}) => {
    if (!self) this.asked.push({ audience, scopes });
    const g = await postJson(`${this.idp}/demo/grant`, { grantor: self ? this.email : this.human, grantee: this.email, audience, scopes, holder: this.agent.holder });
    this.agent.addGrant(g.pair);
  };
  /** The SDK's `obtainWarrants` hook: ONE card with every grant; the demo IdP signs each. */
  obtainAll = async (grants) => {
    const shown = grants.filter((g) => !g.self);
    if (shown.length) this.cards.push(shown);
    for (const g of grants) await this.obtain(g.audience, g.scopes, g);
  };

  /**
   * What a person approves on the manager's first screen, ONE card:
   * - at the paymaster: `pay:charge` up to `cap` (`{ amount, currency,
   *   window }`), the ceiling; `pay:read`; and `pay:fund` (test credit).
   *   The manager keeps this one to itself.
   * - at each audience in `pass` (`{ audience: scopes }`: the record, the
   *   relay): `manage:agents` and the scopes the manager may pass on to this
   *   person's agents.
   * Returns `{ pay, manage: [pair] }`, the `warrant~config_cert` pairs the
   * manager stores.
   */
  async grantToManager(manager, paymasterOrigin, cap, pass = {}) {
    const sign = async (audience, scopes) => {
      const g = await postJson(`${this.idp}/demo/grant`, { grantor: this.human, grantee: manager.email, audience, scopes, holder: manager.holder });
      return { audience, scopes, grantee: manager.email, pair: g.pair };
    };
    const card = [await sign(paymasterOrigin, [{ scope: "pay:charge", cap }, "pay:read", "pay:fund"])];
    for (const [audience, scopes] of Object.entries(pass)) card.push(await sign(audience, ["manage:agents", ...scopes]));
    this.asked.push(...card.map(({ pair, ...shown }) => shown));
    this.cards.push(card.map(({ pair, ...shown }) => shown));
    return { pay: card[0].pair, manage: card.slice(1).map((g) => g.pair) };
  }

  /** My sign-in to the manager, as myself: nobody's grant is behind it. */
  async #signIn(managerOrigin) {
    if (!this.agent.warrantedAudiences().includes(managerOrigin)) await this.obtain(managerOrigin, ["login"], { self: true });
    return this.agent.assertionFor(managerOrigin);
  }

  /**
   * Ask the manager for my managed grants (`POST /api/grants`, signed in as
   * myself) and hold them. With `audience`, return that one's five objects
   * instead: the SDK's `renewGrant` hook.
   */
  managedGrants = async (managerOrigin, audience) => {
    const r = await postJson(`${managerOrigin}/api/grants`, { presentation: await this.#signIn(managerOrigin) });
    if (audience) return r.grants.find((g) => g.audience === audience)?.grant ?? null;
    for (const g of r.grants) this.agent.addManagedGrant(g.grant);
    return r.grants.map((g) => g.audience);
  };

  /** The HUMAN's own login presentation (self-grant) — for the ledger page. */
  async humanPresentationFor(audience) {
    if (!this.humanAgent.warrantedAudiences().includes(audience)) {
      const g = await postJson(`${this.idp}/demo/grant`, { grantor: this.human, grantee: this.human, audience, scopes: ["login"], holder: this.humanAgent.holder });
      this.humanAgent.addGrant(g.pair);
    }
    return this.humanAgent.assertionFor(audience);
  }
}

/** The SDK's `verify` hook, answered by the demo IdP (it pins its own key). */
export const verifyVia = (idp) => async (presentation, audience) => postJson(`${idp}/demo/verify`, { presentation, audience });
