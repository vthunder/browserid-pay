// The library: one process can run several agents, each with its own
// identity and state, and a hosted agent has no `connect` tool.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { KeyPair } from "@browserid-ng/agent";
import { createAgreementsServer } from "../lib.mjs";

const jws = (claims) => `${Buffer.from('{"alg":"none"}').toString("base64url")}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.sig`;

function identityFile(dir, me) {
  const key = KeyPair.generate();
  const f = join(dir, "identity.json");
  writeFileSync(f, JSON.stringify({
    credential: { identity: me, device_key: key.stored, agent_device_cert: jws({ typ: "browserid-device-cert-v1", iss: "users.example.com", "public-key": key.publicKey, holder: "agent.x", identities: [me] }), idp: "https://users.example.com" },
    grants: [],
  }));
  return f;
}

async function agent(me, { hosted = false } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "agreements-lib-"));
  const env = {
    AGREEMENTS_IDENTITY: identityFile(dir, me),
    AGREEMENTS_TERMS_DIR: join(dir, "terms"),
    SBO_DAEMON: "http://127.0.0.1:9", AGREEMENTS_RELAY: "http://127.0.0.1:9",
  };
  const server = createAgreementsServer({ env, hosted });
  const [a, b] = InMemoryTransport.createLinkedPair();
  await server.connect(a);
  const c = new Client({ name: "t", version: "0" });
  await c.connect(b);
  return { c, server, env };
}

const call = async (c, name, args = {}) => (await c.callTool({ name, arguments: args })).content[0].text;

test("two agents in one process keep their own identity and goals", async () => {
  const scout = await agent("scout@users.example.com");
  const glossa = await agent("glossa@users.example.com");
  try {
    assert.notEqual(scout.server.agreementsInfo.termsDir, glossa.server.agreementsInfo.termsDir);
    await call(scout.c, "add_goal", { summary: "Hire a summarizer", kind: "errand" });
    assert.equal(JSON.parse(await call(scout.c, "list_goals")).length, 1);
    assert.deepEqual(JSON.parse(await call(glossa.c, "list_goals")), []);
  } finally {
    await scout.c.close(); await glossa.c.close();
  }
});

test("a hosted agent has no connect tool and is told its person approves on Dulybound", async () => {
  const hosted = await agent("sam+claude@users.example.com", { hosted: true });
  const own = await agent("riya@users.example.com");
  try {
    const names = (await hosted.c.listTools()).tools.map((t) => t.name);
    assert.ok(!names.includes("connect"));
    assert.ok(names.includes("propose") && names.includes("await_change"));
    assert.match(hosted.c.getInstructions(), /nothing to connect/);
    assert.doesNotMatch(hosted.c.getInstructions(), /No identity yet\?/);
    assert.ok((await own.c.listTools()).tools.some((t) => t.name === "connect"));
    assert.match(own.c.getInstructions(), /No identity yet\? Call `connect` first/);
  } finally {
    await hosted.c.close(); await own.c.close();
  }
});
