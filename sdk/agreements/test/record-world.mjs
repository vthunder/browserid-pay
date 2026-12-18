// The fakes' world, on the real record: `record-dev` (dulybound-record, for
// tests only) runs the record on localhost with a made-up issuer and hands a
// presentation to whoever asks. The agents and the stand-in services then
// write real signed entries, and the record's own rules decide what fits.
//
// Set RECORD_DEV_BIN to the built binary; without it these tests are skipped.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { KeyPair } from "@browserid-ng/agent";
import { Agreements, MemoryChain } from "../index.mjs";
import { RecordChain } from "../src/record-chain.mjs";
import { Trust } from "../src/record.mjs";
import { FakeAgent, fakePaymaster, fakeAdjudicator, fakeManager, PAYMASTER, JUDGE, FUND } from "./fakes.mjs";

export const RECORD_DEV_BIN = process.env.RECORD_DEV_BIN || null;

/** A fake agent whose presentations for the record are real ones, from record-dev. */
class DevAgent extends FakeAgent {
  constructor(email, { person, record }) { super(email, { person }); this.record = record; }
  async #real(audience) {
    const g = this.grants.get(audience);
    const r = await fetch(`${this.record}/dev/presentation`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ identity: this.email, person: g.grantor, scopes: g.scopes }) });
    const { presentation, access_seed } = await r.json();
    return { presentation, accessKey: KeyPair.fromSeed(Buffer.from(access_seed, "base64url")), accessCert: presentation.split("~")[0] };
  }
  async assertionFor(audience) {
    const fake = await super.assertionFor(audience); // throws NoWarrantError without a grant
    return audience === this.record ? (await this.#real(audience)).presentation : fake;
  }
  async assertionWithAccessKey(audience) {
    const fake = await super.assertionWithAccessKey(audience);
    return audience === this.record ? this.#real(audience) : fake;
  }
}

export async function recordWorld({ windows, index = "http://127.0.0.1:1", holds = null } = {}) {
  const proc = spawn(RECORD_DEV_BIN, [], { stdio: ["ignore", "pipe", "inherit"] });
  const dev = JSON.parse(await new Promise((ok, no) => { createInterface({ input: proc.stdout }).once("line", ok); proc.once("exit", () => no(new Error("record-dev did not start"))); }));
  process.once("exit", () => proc.kill());
  const trust = Trust.fromKeys({ log: dev.log, countersigners: [] });
  // Listings and /sys/ are not on the record: the stand-ins keep them here.
  const side = new MemoryChain();
  let pending = [];
  const errors = [];
  const settled = async () => { while (pending.length) { const p = pending; pending = []; await Promise.all(p); } };

  class WorldChain extends RecordChain {
    async get(path, id) { await settled(); return path.startsWith("/agreements/") ? super.get(path, id) : side.get(path, id); }
    async list(prefix) { await settled(); return prefix.startsWith("/agreements/") ? super.list(prefix) : side.list(prefix); }
  }
  const chainFor = (email, person = email) => {
    const agent = new DevAgent(email, { person, record: dev.url });
    return { agent, chain: new WorldChain({ url: dev.url, trust, freshMs: 0 }) };
  };

  // The stand-in services write as themselves, and read as the paymaster,
  // which every deal here names.
  const services = new Map();
  const service = (identity) => {
    if (!services.has(identity)) {
      const s = chainFor(identity);
      s.agent.grant(dev.url, ["record:write"]);
      s.chain.attach(s.agent);
      services.set(identity, s.chain);
    }
    return services.get(identity);
  };
  const chain = {
    repo: dev.url,
    get: (path, id) => service(PAYMASTER).get(path, id),
    list: (prefix) => service(PAYMASTER).list(prefix),
    now: () => service(PAYMASTER).now(),
    put(path, id, payload, author = "sys") {
      if (!path.startsWith("/agreements/")) return side.put(path, id, payload, author);
      pending.push(service(author).write({ path, id, payload }).catch((e) => { errors.push({ path, id, author, code: e.code, detail: e.detail || e.message }); }));
      return true;
    },
  };

  const paymaster = await fakePaymaster(chain, { holds });
  const judge = await fakeAdjudicator(chain);
  const manager = await fakeManager(chain, { paymaster: paymaster.origin });
  side.put("/sys/", "contribution", { recipient: FUND, suggested_percentage: 1.0 });
  side.put(`/providers/paymasters/${PAYMASTER}/`, "listing", paymaster.listing, PAYMASTER);
  side.put(`/providers/adjudicators/${JUDGE}/`, "listing", judge.listing, JUDGE);
  const mk = (email, person, limits = {}) => {
    const { agent, chain: mine } = chainFor(email, person);
    paymaster.account(person, { balance: 100000 });
    manager.connect(person);
    manager.connectAgent(email, person, limits);
    const sdk = new Agreements({ agent, chain: mine, manager: manager.origin, obtainWarrants: agent.obtainAll, http: fetch, index, windows });
    return { agent, sdk };
  };
  return {
    dev, chain, side, paymaster, judge, manager, mk, errors, settled,
    alice: mk("alice@x.test", "al@people.test"), bob: mk("bob@y.test", "bo@people.test"),
    close: async () => { await Promise.all([paymaster, judge, manager].map((s) => s.close())); proc.kill(); },
  };
}
