// An agent for the local demo: the real `@browserid-ng/agent` DeviceAgent
// (mints access certs, builds presentations, signs envelopes) holding a
// credential the demo IdP issued. The person's consent card is replaced by
// `demo-idp`'s `/demo/grant`, which signs the warrant as the grantor.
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
   * (a distinct grantee) and the person is the grantor of its record-write
   * grant, so the record says whose agent wrote each entry. The agent holds
   * nothing at the paymaster: the person's account is reached through the
   * manager.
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
   * The grant a person gives a manager at a paymaster: `pay:setup`, and
   * `pay:commit` up to `cap` (`{ amount, currency, window }`), the ceiling.
   * Returns the `warrant~config_cert` pair the manager stores.
   */
  async grantToManager(manager, paymasterOrigin, cap) {
    const scopes = ["pay:setup", { scope: "pay:commit", cap }];
    this.asked.push({ audience: paymasterOrigin, scopes, grantee: manager.email });
    const g = await postJson(`${this.idp}/demo/grant`, { grantor: this.human, grantee: manager.email, audience: paymasterOrigin, scopes, holder: manager.holder });
    return g.pair;
  }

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
