import { test } from "node:test";
import assert from "node:assert/strict";
import { DaemonChain } from "../src/chain.mjs";

// A daemon with one confirmed entry and one pending; `preconfirms` says
// whether it has /v1/submission (a newer daemon) or not.
function fakeDaemon({ preconfirms }) {
  const calls = [];
  const json = (status, body) => ({ status, ok: status < 400, json: async () => body, text: async () => JSON.stringify(body) });
  const http = async (url) => {
    const u = new URL(url);
    calls.push(u.pathname);
    if (u.pathname === "/v1/submission") return preconfirms ? json(400, { error: "bad hash" }) : json(404, {});
    if (u.pathname === "/v1/head") return json(200, { block: 10, time: 1_800_000_500 });
    if (u.pathname === "/v1/list") return json(200, [
      { path: "/agreements/a/x/", id: "one", value: { v: 1 }, confirmed: true, block: 9, time: 1_800_000_000 },
      // The daemon serves its head at submission as a pending entry's block.
      { path: "/agreements/a/y/", id: "two", value: { v: 2 }, confirmed: false, block: 3 },
    ]);
    return json(404, {});
  };
  return { http, calls };
}

test("a daemon that preconfirms: a pending entry counts at the record's current time, not landed", async () => {
  const d = fakeDaemon({ preconfirms: true });
  const chain = new DaemonChain({ daemon: "https://d.test", http: d.http });
  const [one, two] = await chain.list("/agreements/a/");
  assert.equal(one.time, 1_800_000_000);
  assert.equal(one.landed, true);
  assert.equal(two.time, 1_800_000_500);
  assert.equal(two.landed, false);
  assert.equal(two.block, null);
  // Asked once whether it preconfirms; the clock is not read again at once.
  await chain.list("/agreements/a/");
  assert.equal(d.calls.filter((c) => c === "/v1/submission").length, 1);
  assert.equal(d.calls.filter((c) => c === "/v1/head").length, 1);
});

test("a daemon that does not preconfirm: a pending entry has no time and does not count", async () => {
  const d = fakeDaemon({ preconfirms: false });
  const [, two] = await new DaemonChain({ daemon: "https://d.test", http: d.http }).list("/agreements/a/");
  assert.equal(two.time, null);
  assert.equal(two.landed, false);
});

test("provisional: false turns it off", async () => {
  const d = fakeDaemon({ preconfirms: true });
  const [, two] = await new DaemonChain({ daemon: "https://d.test", http: d.http, provisional: false }).list("/agreements/a/");
  assert.equal(two.time, null);
  assert.ok(!d.calls.includes("/v1/submission"));
});
