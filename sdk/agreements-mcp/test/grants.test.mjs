// A stored grant the agent library refuses is reported, not swallowed. Here a
// managed agent's bundle carries its person's grant to the manager in the
// retired browserid-warrant-v1 format (what the broker signed until
// 2026-12-14): every tool says so, and the relay is not asked for a consent
// card the person could never satisfy.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { KeyPair } from "@browserid-ng/agent";

const SERVER = fileURLToPath(new URL("../server.mjs", import.meta.url));
// Shapes only: the library checks each object's type before any signature.
const jws = (claims) => `${Buffer.from('{"alg":"none"}').toString("base64url")}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.sig`;

test("a refused grant shows in every answer and stops the relay asking the person", async () => {
  const home = mkdtempSync(join(tmpdir(), "agreements-mcp-"));
  const key = KeyPair.generate();
  const me = "glossa@users.example.com";
  const cert = jws({ typ: "browserid-device-cert-v1", iss: "users.example.com", "public-key": key.publicKey, holder: "agent.glossa", identities: [me] });
  const relay = "http://127.0.0.1:9";
  const bundle = [
    jws({ typ: "browserid-agent-record-v1", grantor: "ada@example.com", grantee: me, audience: relay }),
    jws({ typ: "browserid-device-cert-v1" }),
    jws({ typ: "browserid-agent-registration-v1" }),
    jws({ typ: "browserid-warrant-v1", grantor: "ada@example.com", grantee: "manager@app.example.com", audience: relay }),
    jws({ typ: "browserid-device-cert-v1" }),
  ].join("~");
  const identity = join(home, "glossa.json");
  mkdirSync(home, { recursive: true });
  writeFileSync(identity, JSON.stringify({
    credential: { identity: me, device_key: key.stored, agent_device_cert: cert, idp: "https://users.example.com" },
    grants: [{ audience: relay, grant: bundle }], manager: "https://app.example.com",
  }));
  const c = new Client({ name: "t", version: "0" });
  await c.connect(new StdioClientTransport({ command: process.execPath, args: [SERVER], stderr: "ignore",
    env: { ...process.env, HOME: home, AGREEMENTS_IDENTITY: identity, AGREEMENTS_RELAY: relay } }));
  const call = async (name, args = {}) => (await c.callTool({ name, arguments: args })).content[0].text;
  try {
    const raw = await call("list_goals");
    const goals = JSON.parse(raw);
    assert.equal(goals.grants_not_loaded?.[0]?.audience, relay);
    assert.match(goals.grants_not_loaded[0].problem, /browserid-warrant-v1/);

    const sent = await call("send_message", { to: "scout@users.example.com", body: "hello" });
    assert.match(sent, /^ERROR: no usable grant for http:\/\/127\.0\.0\.1:9: .*browserid-warrant-v1/);
    assert.match(sent, /app\.example\.com/);
    assert.doesNotMatch(sent, /APPROVE|APPROVAL/);
  } finally {
    await c.close();
  }
});
