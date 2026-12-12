// Connecting to a manager: the request shapes Dulybound checks, and what the
// credentials become.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { KeyPair } from "@browserid-ng/agent";
import { startConnect, checkConnect, refreshCredentials, fromCredentials } from "../index.mjs";

const claims = (jws) => JSON.parse(Buffer.from(jws.split(".")[1], "base64url").toString());
const bh = (s) => createHash("sha256").update(s).digest("base64url");

function fakeManager(answer) {
  const calls = [];
  const http = async (url, init) => {
    calls.push({ url, headers: init.headers, body: init.body });
    const r = answer(url, init);
    return { ok: (r.code ?? 200) < 400, status: r.code ?? 200, json: async () => r.body };
  };
  return { http, calls };
}

const CREDS = {
  identity: "scout-a1b2@users.example.com", owner: "ada@example.com", manager: "manager@example.com",
  idp: "https://users.example.com", access_mint: "https://users.example.com/access/mint",
  device_cert: "dc", holder: "h", kind: "hiring", limits: { budget: "20" }, share_deals: true,
  grants: [{ audience: "sbo+raw://avail:turing:506/", bundle: "a~b~c~d~e", expires_at: 9 }],
  sign_in: { audience: "https://app.example.com", grant: "w~c", expires_at: 8 },
  refresh: "https://app.example.com/api/agents/credentials",
};

test("start sends the agent's public key and keeps the secret half", async () => {
  const { http, calls } = fakeManager(() => ({ body: { link: "https://app.example.com/connect/7Q4-M2K", code: "7Q4-M2K", expires_at: 100, poll: "https://app.example.com/api/connect/poll", interval: 2 } }));
  const s = await startConnect("https://app.example.com/", { name: "Scout", kind: "hiring", wants: { budget: "20", single_deal: "5" } }, { http });
  const sent = JSON.parse(calls[0].body);
  assert.equal(calls[0].url, "https://app.example.com/api/connect");
  assert.equal(sent.public_key, KeyPair.fromStored(s.key).publicKey);
  assert.ok(!calls[0].body.includes(s.key.slice(8)), "the key's secret never leaves");
  assert.deepEqual([s.code, s.interval], ["7Q4-M2K", 2]);
});

test("a poll is proved by the agent's key over the code", async () => {
  const key = KeyPair.generate();
  const started = { origin: "https://app.example.com", key: key.stored, code: "7Q4-M2K", poll: "https://app.example.com/api/connect/poll", expires_at: 1e12, interval: 1 };
  const { http, calls } = fakeManager(() => ({ body: { status: "pending" } }));
  assert.deepEqual(await checkConnect(started, { http }), { status: "pending" });
  const { proof } = JSON.parse(calls[0].body);
  const c = claims(proof);
  assert.deepEqual([c.htm, c.htu, c.bh], ["POST", started.poll, bh("7Q4-M2K")]);
});

test("done turns into a credential, managed grants and the sign-in", async () => {
  const key = KeyPair.generate();
  const started = { origin: "https://app.example.com", key: key.stored, code: "X", poll: "https://app.example.com/api/connect/poll" };
  const { http } = fakeManager(() => ({ body: { status: "done", ...CREDS } }));
  const r = await checkConnect(started, { http });
  assert.equal(r.status, "done");
  assert.deepEqual(r.credential, { identity: CREDS.identity, device_key: key.stored, agent_device_cert: "dc", idp: CREDS.idp, access_mint: CREDS.access_mint });
  assert.deepEqual(r.grants.map((g) => [g.audience, g.grant]), [["sbo+raw://avail:turing:506/", "a~b~c~d~e"], ["https://app.example.com", "w~c"]]);
  assert.equal(r.manager, "https://app.example.com");
  assert.equal(r.refresh, CREDS.refresh);
});

test("refresh puts its proof in the header over the exact body; a paused agent is told why", async () => {
  const key = KeyPair.generate();
  const { http, calls } = fakeManager(() => ({ code: 403, body: { error: "This agent is paused by its owner.", reason: "paused" } }));
  const r = await refreshCredentials(CREDS.refresh, CREDS.identity, key.stored, { http });
  assert.deepEqual([r.status, r.reason], ["refused", "paused"]);
  assert.equal(claims(calls[0].headers.proof).bh, bh(calls[0].body));
  assert.deepEqual(fromCredentials(CREDS, key.stored).grants.length, 2);
});
