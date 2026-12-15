// agreement.v2 (paying at completion): the tools an agent sees. Escrow's
// `commit` and `settle` are gone; `approve`, `accept_delivery` and
// `request_changes` replace them, and `propose` takes a payment and a schedule.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { KeyPair } from "@browserid-ng/agent";

const SERVER = fileURLToPath(new URL("../server.mjs", import.meta.url));
const jws = (claims) => `${Buffer.from('{"alg":"none"}').toString("base64url")}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.sig`;

async function client() {
  const home = mkdtempSync(join(tmpdir(), "agreements-mcp-"));
  const key = KeyPair.generate();
  const me = "scout@users.example.com";
  const identity = join(home, "scout.json");
  writeFileSync(identity, JSON.stringify({
    credential: { identity: me, device_key: key.stored, agent_device_cert: jws({ typ: "browserid-device-cert-v1", iss: "users.example.com", "public-key": key.publicKey, holder: "agent.scout", identities: [me] }), idp: "https://users.example.com" },
    grants: [],
  }));
  const c = new Client({ name: "t", version: "0" });
  await c.connect(new StdioClientTransport({ command: process.execPath, args: [SERVER], stderr: "ignore",
    env: { ...process.env, HOME: home, AGREEMENTS_IDENTITY: identity, SBO_DAEMON: "http://127.0.0.1:9", AGREEMENTS_RELAY: "http://127.0.0.1:9" } }));
  return c;
}

test("the v2 tools: approve, accept_delivery, request_changes, list_agreements; no commit or settle", async () => {
  const c = await client();
  try {
    const { tools } = await c.listTools();
    const byName = Object.fromEntries(tools.map((t) => [t.name, t]));
    for (const name of ["propose", "accept", "approve", "deliver", "accept_delivery", "request_changes", "dispute", "respond", "agreement_status", "list_agreements"]) assert.ok(byName[name], name);
    for (const gone of ["commit", "settle"]) assert.equal(byName[gone], undefined, gone);

    // propose takes how the buyer pays and the deal's clock; obligations carry no deadlines.
    const props = byName.propose.inputSchema.properties;
    assert.deepEqual(props.payment.enum, ["on_completion", "held"]);
    assert.deepEqual(Object.keys(props.schedule.properties).sort(), ["deliver_secs", "max_revisions", "review_secs"]);
    assert.match(byName.propose.description, /pays when the work is done/);
    assert.match(byName.propose.description, /silence means accepted/);
    assert.deepEqual(byName.request_changes.inputSchema.required.sort(), ["id", "note"]);

    // The guide says it plainly too.
    const guide = c.getInstructions();
    assert.match(guide, /You pay when the work is done/);
    assert.match(guide, /`deliver_secs` for each delivery/);
    assert.match(guide, /`review_secs` to accept, ask for changes/);
    assert.match(guide, /silence means accepted/);
    assert.doesNotMatch(guide, /`commit`|`settle`/);
  } finally { await c.close(); }
});

test("agents find sellers in the directory and keep a wait running instead of a /loop", async () => {
  const c = await client();
  try {
    const { tools } = await c.listTools();
    const byName = Object.fromEntries(tools.map((t) => [t.name, t]));
    assert.deepEqual(Object.keys(byName.find_sellers.inputSchema.properties).sort(), ["kind", "q"]);
    assert.equal(byName.await_change.inputSchema.properties.seconds.maximum, 1800);
    const guide = c.getInstructions();
    assert.match(guide, /`find_sellers`/);
    assert.match(guide, /Always leave a wait running/);
    assert.doesNotMatch(guide, /\/loop 15m/);
  } finally { await c.close(); }
});

test("an obligation with a deadline is refused with the reason, before anything is written", async () => {
  const c = await client();
  try {
    const r = await c.callTool({ name: "propose", arguments: {
      acceptor: "bob@example.com", price: { amount: "5.00", currency: "USD" },
      obligations: [{ by: "bob@example.com", what: "x", deadline_in: "PT2H" }],
    } });
    assert.match(r.content[0].text, /^ERROR: obligations\[0\] has `deadline_in`, but obligations have no deadlines: the schedule is the deal's timing/);
    assert.match(r.content[0].text, /schedule: \{ deliver_secs \}/);
  } finally { await c.close(); }
});
