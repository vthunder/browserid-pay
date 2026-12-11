// A stub sbo-daemon for the local demo: the read routes the SDK and the judge
// use (`/v1/object`, `/v1/list`, always with `repo=`), plus `POST /v1/submit`
// that accepts a signed wire message and stores it — first write wins per
// (path, id), record order = arrival order. It applies the record's rule for
// agreements: a write under `/agreements/` is refused unless it is at
// `/agreements/<id>/<writer>/…` and comes from that writer. Each object is given the time it
// arrived (UNIX seconds, the machine's clock) and `GET /v1/head` reports the
// record's current time, which never runs behind the newest object. Each
// object also carries `grantor`: whose grant it was written under, when that
// is not the writer (read off the presentation's warrant). No signature
// checks: the stub only has to behave like an honest indexer of what was
// posted, and the services verify what is presented to them themselves.
import { createServer } from "node:http";
import { parseEnvelope, canonicalize, agreementWriteAllowed } from "@browserid-ng/agreements";
import { createHash } from "node:crypto";

const b64uJson = (s) => JSON.parse(Buffer.from(s, "base64url").toString("utf8"));

export class StubDaemon {
  constructor() { this.objects = []; this.server = null; this.origin = null; this.lastTime = 0; }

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
   * Store one wire message. Creator = Owner, else the presentation's grantee,
   * else the key. Grantor = the grantor of the presentation's warrant.
   */
  submit(wire) {
    const { headers, payload } = parseEnvelope(wire);
    let warrant = null;
    if (headers["Auth-Cert"]) {
      try { warrant = b64uJson(headers["Auth-Cert"].split("~")[2].split(".")[1]); } catch {}
    }
    const creator = headers.Owner || warrant?.grantee || headers["Public-Key"];
    let value = payload.toString("utf8");
    try { value = JSON.parse(value); } catch {}
    const ok = this.put(headers.Path, headers.ID, value, creator, headers["Content-Schema"] || null, warrant?.grantor || null);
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
          const r = this.submit(Buffer.concat(chunks));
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
