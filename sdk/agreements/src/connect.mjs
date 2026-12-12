// Connecting an agent to a manager (Dulybound's agent API).
//
//   const started = await startConnect("https://app.dulybound.org", { name: "Scout", kind: "hiring", wants: { budget: "200", single_deal: "50" } });
//   show(started.link, started.code);                 // the person opens the link and allows
//   const done = await pollConnect(started);          // { status: "done", credential, grants, manager, … }
//   const agent = new DeviceAgent(done.credential);
//   for (const g of done.grants) addStoredGrant(agent, g.grant);
//
// The agent makes its own key here and never sends it anywhere: the manager
// learns only the public half, and every later call is proved with it. What
// comes back is a managed identity (the manager's handle domain), its device
// cert, one managed grant per audience (the record, the relay) and a sign-in
// at the manager's origin. Agent records last a day; `refreshCredentials`
// asks for fresh ones with the same key.
import { KeyPair, requestProof } from "@browserid-ng/agent";

const trim = (u) => String(u).replace(/\/+$/, "");

async function post(url, body, headers = {}, http = fetch) {
  const text = typeof body === "string" ? body : JSON.stringify(body);
  const res = await http(url, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: text });
  const json = await res.json().catch(() => ({}));
  if (res.status === 403 && json.reason) return { status: "refused", reason: json.reason, error: json.error };
  if (!res.ok) {
    const e = new Error(`${url}: ${res.status} ${json.error || json.message || ""}`.trim());
    e.status = res.status;
    throw e;
  }
  return json;
}

/**
 * Ask `origin` to connect a new agent. Returns the link and code to show the
 * person, plus `key` (the agent's new key, stored form): keep the whole result
 * until `pollConnect` says done, it is what proves the poll.
 *
 * @param {string} origin  the manager, e.g. https://app.dulybound.org
 * @param {{ name: string, kind: "hiring"|"selling", wants: object, label?: string, key?: string }} o
 *   `wants`: `{ budget, single_deal, min_rating? }` (hiring) or `{ max_job, min_rating? }` (selling), dollars.
 */
export async function startConnect(origin, o, { http = fetch } = {}) {
  const key = o.key ? KeyPair.fromStored(o.key) : KeyPair.generate();
  const body = { name: o.name, kind: o.kind, wants: o.wants || {}, public_key: key.publicKey };
  if (o.label) body.label = o.label;
  const r = await post(`${trim(origin)}/api/connect`, body, {}, http);
  return { origin: trim(origin), key: key.stored, link: r.link, code: r.code, expires_at: r.expires_at, poll: r.poll, interval: r.interval || 3 };
}

/** Turn the manager's credentials body into what a DeviceAgent and the SDK hold. */
export function fromCredentials(body, storedKey) {
  const credential = { identity: body.identity, device_key: storedKey, agent_device_cert: body.device_cert, idp: body.idp, access_mint: body.access_mint };
  const grants = (body.grants || []).map((g) => ({ audience: g.audience, grant: g.bundle, expires_at: g.expires_at }));
  if (body.sign_in?.grant) grants.push({ audience: body.sign_in.audience, grant: body.sign_in.grant, expires_at: body.sign_in.expires_at });
  return {
    credential,
    grants,
    manager: body.sign_in?.audience || null,
    refresh: body.refresh || null,
    identity: body.identity,
    owner: body.owner,
    kind: body.kind,
    limits: body.limits,
    share_deals: body.share_deals,
  };
}

/**
 * Ask once what became of a connect link. `started` is what `startConnect`
 * returned. Answers `{ status: "pending" | "declined" | "expired" }`,
 * `{ status: "refused", reason }`, or `{ status: "done", ...fromCredentials }`.
 */
export async function checkConnect(started, { http = fetch } = {}) {
  const key = KeyPair.fromStored(started.key);
  const poll = started.poll || `${started.origin}/api/connect/poll`;
  const proof = requestProof(key, "POST", poll, Buffer.from(started.code));
  const r = await post(poll, { code: started.code, proof }, {}, http);
  if (r.status !== "done") return r;
  return { status: "done", ...fromCredentials(r, started.key) };
}

/** Poll until the link is used, declined or expired (or `signal` aborts). */
export async function pollConnect(started, { http = fetch, signal } = {}) {
  for (;;) {
    const r = await checkConnect(started, { http });
    if (r.status !== "pending") return r;
    if (Date.now() / 1000 > (started.expires_at || Infinity) + 5) return { status: "expired" };
    await new Promise((res, rej) => {
      const t = setTimeout(res, started.interval * 1000);
      signal?.addEventListener("abort", () => { clearTimeout(t); rej(signal.reason); }, { once: true });
    });
  }
}

/**
 * Fresh 24-hour agent records from the manager, proved with the agent's key.
 * `refresh` is the URL the credentials named; answers like `checkConnect`
 * (`done` or `refused` with `reason`: paused | cut_off | removed | not_allowed).
 */
export async function refreshCredentials(refresh, identity, storedKey, { http = fetch } = {}) {
  const key = KeyPair.fromStored(storedKey);
  const body = JSON.stringify({ identity });
  const proof = requestProof(key, "POST", refresh, Buffer.from(body));
  const r = await post(refresh, body, { proof }, http);
  if (r.status === "refused") return r;
  return { status: "done", ...fromCredentials(r, storedKey) };
}
