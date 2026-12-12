// A stub sbo-daemon for the local demo: the read routes the SDK and the judge
// use (`/v1/object`, `/v1/list`, always with `repo=`), plus `POST /v1/submit`
// that accepts a signed wire message and stores it — first write wins per
// (path, id), record order = arrival order. It applies the record's rule for
// agreements: a write under `/agreements/` is refused unless it is at
// `/agreements/<id>/<writer>/…` and comes from that writer. Each object is given the time it
// arrived (UNIX seconds, the machine's clock) and `GET /v1/head` reports the
// record's current time, which never runs behind the newest object. Each
// object also carries `grantor`: whose grant it was written under, when that
// is not the writer.
//
// Who wrote, and for whom, is read from the presentation by type, never by
// position: the writer is the innermost record's grantee (for a managed
// agent's seven objects, the agent) and the grantor is the root grant's (the
// owner). The manager is neither. With a `verify` hook (the demo gives it
// demo-idp's `/demo/verify`), a write's presentation must verify for the repo,
// every revocation bit included, or the write is refused: that is how a
// cut-off agent's next write fails here, as it does at the real record.
// Without the hook nothing is checked, and the stub only behaves like an
// honest indexer of what was posted.
import { createServer } from "node:http";
import { parseEnvelope, canonicalize, agreementWriteAllowed, presentationRecords } from "@browserid-ng/agreements";
import { createHash } from "node:crypto";

export class StubDaemon {
  /** @param {object} [o] @param {function} [o.verify] async (presentation, audience) => { ok, email, grantee, reason } @param {string} [o.repo] the one repo this stub is, for a submit that names none */
  constructor({ verify = null, repo = null } = {}) { this.objects = []; this.server = null; this.origin = null; this.lastTime = 0; this.verify = verify; this.repo = repo; }

  /** The record's clock: wall-clock seconds, never going backwards. */
  now() { return (this.lastTime = Math.max(this.lastTime, Math.floor(Date.now() / 1000))); }

  put(path, id, value, creator = "sys", schema = null, grantor = null) {
    if (!agreementWriteAllowed(path, creator)) throw new Error(`policy: ${creator} may not write ${path}`);
    if (this.objects.some((o) => o.path === path && o.id === id)) return false;
    this.objects.push({ path, id, creator, grantor: grantor && grantor !== creator ? grantor : null, value, content_schema: schema, block: 100 + this.objects.length, time: this.now(), confirmed: true });
    return true;
  }

  get(path, id) { return this.objects.find((o) => o.path === path && o.id === id) || null; }

  /**
   * Store one wire message written for `repo`. Creator = Owner, else the
   * presentation's acting identity, else the key. Grantor = the grantor of
   * the presentation's root grant.
   */
  async submit(wire, repo) {
    const { headers, payload } = parseEnvelope(wire);
    let actor = null, grantor = null;
    if (headers["Auth-Cert"]) {
      if (this.verify) {
        const v = await this.verify(headers["Auth-Cert"], repo || this.repo);
        if (!v?.ok) throw new Error(`unauthorized: ${v?.reason || "the presentation did not verify"}`);
        [actor, grantor] = [v.grantee, v.email];
      } else {
        const r = presentationRecords(headers["Auth-Cert"]);
        [actor, grantor] = [r?.record.grantee ?? null, r?.root.grantor ?? null];
      }
    }
    const creator = headers.Owner || actor || headers["Public-Key"];
    let value = payload.toString("utf8");
    try { value = JSON.parse(value); } catch {}
    const ok = this.put(headers.Path, headers.ID, value, creator, headers["Content-Schema"] || null, grantor);
    return { ok, path: headers.Path, id: headers.ID, creator };
  }

  #view(o) {
    // object_hash: sha256 over the canonical payload, for readers that want one.
    const object_hash = createHash("sha256").update(typeof o.value === "string" ? o.value : canonicalize(o.value)).digest("hex");
    return { path: o.path, id: o.id, creator: o.creator, ...(o.grantor ? { grantor: o.grantor } : {}), value: o.value, payload: o.value, content_schema: o.content_schema, block: o.block, time: o.time, object_hash, confirmed: true };
  }

  async listen(port = 0) {
    this.server = createServer(async (req, res) => {
      const u = new URL(req.url, "http://x");
      const json = (code, obj) => { res.writeHead(code, { "content-type": "application/json" }); res.end(JSON.stringify(obj)); };
      if (req.method === "GET" && u.pathname === "/health") return json(200, { ok: true });
      if (req.method === "GET" && u.pathname === "/v1/object") {
        const o = this.get(u.searchParams.get("path"), u.searchParams.get("id"));
        return o ? json(200, this.#view(o)) : json(404, { error: "not found" });
      }
      if (req.method === "GET" && u.pathname === "/v1/list") {
        const prefix = u.searchParams.get("prefix");
        const schema = u.searchParams.get("schema");
        return json(200, this.objects
          .filter((o) => (prefix ? o.path.startsWith(prefix) : true) && (schema ? o.content_schema === schema : true))
          .map((o) => this.#view(o)));
      }
      // The indexer still reads the state root (what it indexed up to).
      if (req.method === "GET" && u.pathname === "/v1/state-root") {
        return json(200, { block: 100 + this.objects.length, state_root: `stub-${this.objects.length}` });
      }
      if (req.method === "GET" && u.pathname === "/v1/head") {
        return json(200, { block: 100 + this.objects.length, time: this.now() });
      }
      if (req.method === "POST" && u.pathname === "/v1/submit") {
        const chunks = [];
        for await (const c of req) chunks.push(c);
        try {
          const r = await this.submit(Buffer.concat(chunks), u.searchParams.get("repo"));
          return json(200, { submission_id: `stub-${this.objects.length}`, ...r });
        } catch (e) { return json(400, { error: String(e.message || e) }); }
      }
      json(404, { error: "no route" });
    });
    await new Promise((r) => this.server.listen(port, "127.0.0.1", r));
    this.origin = `http://127.0.0.1:${this.server.address().port}`;
    return this.origin;
  }

  close() { return new Promise((r) => (this.server ? this.server.close(r) : r())); }
}
