// Two agents on one machine, each with its own AGREEMENTS_IDENTITY, connect at
// the same time. The person allows only Glossa. Scout must keep waiting and
// Glossa's identity must land in Glossa's file. In 0.2.0 both kept the pending
// connect in one shared file: Scout finished Glossa's and saved it as its own.
import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { mkdtempSync, existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const SERVER = fileURLToPath(new URL("../server.mjs", import.meta.url));

async function fakeManager() {
  let n = 0;
  const approved = new Set();
  const srv = http.createServer((req, res) => {
    let b = "";
    req.on("data", (d) => (b += d));
    req.on("end", () => {
      const j = JSON.parse(b || "{}");
      res.setHeader("content-type", "application/json");
      if (req.url === "/api/connect") {
        const code = `${j.name.toUpperCase()}-${++n}`;
        return res.end(JSON.stringify({ link: `http://manager.example/connect/${code}`, code, expires_at: Date.now() / 1000 + 900, poll: `${origin()}/api/connect/poll`, interval: 1 }));
      }
      if (!approved.has(j.code)) return res.end(JSON.stringify({ status: "pending" }));
      const who = j.code.split("-")[0].toLowerCase();
      res.end(JSON.stringify({
        status: "done", identity: `${who}@users.example.com`, owner: "ada@example.com", idp: "https://users.example.com",
        access_mint: "https://users.example.com/mint", device_cert: "dc", holder: "h", kind: "hiring", limits: {}, share_deals: true,
        grants: [], sign_in: { audience: "https://manager.example", grant: "w~c", expires_at: 9 }, refresh: "https://manager.example/r",
      }));
    });
  });
  const origin = () => `http://127.0.0.1:${srv.address().port}`;
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  return { origin: origin(), approve: (code) => approved.add(code), close: () => srv.close() };
}

async function agent(home, name, extraEnv = {}) {
  const env = { ...process.env, HOME: home, AGREEMENTS_IDENTITY: join(home, ".dulybound", `${name}.json`), ...extraEnv };
  const c = new Client({ name, version: "0" });
  await c.connect(new StdioClientTransport({ command: process.execPath, args: [SERVER], env, stderr: "ignore" }));
  return { close: () => c.close(), connect: async (args) => (await c.callTool({ name: "connect", arguments: args })).content[0].text };
}

const identityIn = (f) => (existsSync(f) ? JSON.parse(readFileSync(f, "utf8")).credential.identity : null);

for (const shared of [false, true]) {
  test(`one agent never finishes another's connect (${shared ? "a shared AGREEMENTS_TERMS_DIR" : "default folders"})`, async () => {
    const home = mkdtempSync(join(tmpdir(), "agreements-mcp-"));
    const extra = shared ? { AGREEMENTS_TERMS_DIR: join(home, "shared") } : {};
    const m = await fakeManager();
    const scout = await agent(home, "scout", extra);
    const glossa = await agent(home, "glossa", extra);
    try {
      assert.match(await scout.connect({ name: "Scout", kind: "hiring", manager: m.origin }), /Code: SCOUT-1/);
      assert.match(await glossa.connect({ name: "Glossa", kind: "selling", manager: m.origin }), /Code: GLOSSA-2/);
      m.approve("GLOSSA-2");
      assert.match(await scout.connect({}), /Still waiting[\s\S]*SCOUT-1/);
      assert.match(await glossa.connect({}), /"connected": true/);
      assert.equal(identityIn(join(home, ".dulybound", "scout.json")), null);
      assert.equal(identityIn(join(home, ".dulybound", "glossa.json")), "glossa@users.example.com");
    } finally {
      await scout.close(); await glossa.close(); m.close();
    }
  });
}
