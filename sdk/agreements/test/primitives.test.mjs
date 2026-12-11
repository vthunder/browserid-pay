import test from "node:test";
import assert from "node:assert/strict";
import { canonicalize, commitment, seal, open, generateSealingKey, buildEnvelope, parseEnvelope, chainKey } from "../index.mjs";
import { KeyPair, PublicKey } from "@browserid-ng/agent";
import { readFileSync } from "node:fs";

test("JCS: sorted keys, no whitespace, numbers", () => {
  assert.equal(canonicalize({ b: 1, a: [true, null, "x"], c: { z: 1.5, y: -0 } }), '{"a":[true,null,"x"],"b":1,"c":{"y":0,"z":1.5}}');
  assert.equal(canonicalize({ "é": 1, e: 2 }), '{"e":2,"é":1}');
  assert.equal(canonicalize({ a: undefined, b: 1 }), '{"b":1}');
  assert.match(commitment({ a: 1 }), /^sha256:[0-9a-f]{64}$/);
  assert.equal(commitment({ a: 1, b: 2 }), commitment({ b: 2, a: 1 }));
});

test("sealed-mlkem768-v1 round trip and tamper", () => {
  const k = generateSealingKey();
  const boxed = seal("hello terms", k.publicKey);
  assert.equal(open(boxed, k.secretKey).toString(), "hello terms");
  assert.notEqual(seal("hello terms", k.publicKey), boxed, "fresh encapsulation per seal");
  const other = generateSealingKey();
  assert.throws(() => open(boxed, other.secretKey));
  for (const i of [40, 1088 + 2]) {
    const bad = Buffer.from(boxed, "base64url"); bad[i] ^= 1;
    assert.throws(() => open(bad.toString("base64url"), k.secretKey));
  }
  assert.throws(() => seal("x", Buffer.alloc(32).toString("base64url")), /1184 bytes/);
});

test("sealed-mlkem768-v1 fixed vector (shared with the judge's Rust tests)", () => {
  const v = JSON.parse(readFileSync(new URL("./fixtures/sealed-mlkem768-v1.json", import.meta.url), "utf8"));
  assert.equal(generateSealingKey(Buffer.from(v.secret, "base64url")).publicKey, v.sealing_key);
  assert.equal(open(v.sealed, v.secret).toString(), v.plaintext);
});

test("envelope: canonical header order, hash, signature verifies", () => {
  const kp = KeyPair.generate();
  const { wire, headers } = buildEnvelope({
    action: "post", path: "/agreements/agr_x/", id: "proposal", payload: Buffer.from('{"v":1}'),
    schema: "agreement.proposal.v1", authCert: "a~b~c~d", publicKeyHex: chainKey(kp.publicKey),
    sign: (b) => kp.signRaw(b),
  });
  const text = wire.toString("utf8");
  const lines = text.split("\n\n")[0].split("\n");
  assert.deepEqual(lines.map((l) => l.split(":")[0]), [
    "SBO-Version", "Action", "Path", "ID", "Type", "Content-Type", "Content-Length", "Content-Hash",
    "Content-Schema", "Auth-Cert", "Public-Key", "Signature",
  ]);
  assert.equal(headers["Content-Length"], "7");
  assert.equal(text.endsWith('\n\n{"v":1}'), true);
  // Signature covers all headers but Signature, plus the blank line.
  const canonical = lines.filter((l) => !l.startsWith("Signature:")).join("\n") + "\n\n";
  assert.equal(headers["SBO-Version"], "0.6");
  assert.equal(headers["Public-Key"], `mldsa44:${Buffer.from(kp.publicRaw).toString("hex")}`);
  const sig = Buffer.from(headers.Signature, "hex").toString("base64url");
  assert.equal(PublicKey.parse(kp.publicKey).verify(Buffer.from(canonical), sig), true);
  assert.throws(() => chainKey("no-algorithm"), /typed key/);
  const back = parseEnvelope(wire);
  assert.equal(back.headers.ID, "proposal");
  assert.equal(back.payload.toString(), '{"v":1}');
  assert.throws(() => buildEnvelope({ path: "/x", id: "y", publicKeyHex: "k", sign: () => new Uint8Array(64) }), /end with/);
});

test("terms commitment: two parts, one value, pinned against the Rust services", async () => {
  const { termsParts, termsCommitment, combineParts } = await import("../src/jcs.mjs");
  // The same terms as crates/chain/src/terms.rs `the_commitment_matches_the_sdk`.
  const terms = { v: 1, id: "agr_t", salt: "r", money_salt: "m", title: "ten summaries",
    obligations: [{ by: "b@y", what: "deliver", deadline_block: 9 }],
    price: { amount: "50.00", currency: "USD" }, fees: { paymaster: "0.50", adjudicator: "5.00" },
    contribution: { recipient: "fund@dsp.fyi", percentage: 1.5 }, latest_deadline_block: 9, evidence: "ten files" };
  const { money, rest } = termsParts(terms);
  assert.deepEqual(Object.keys(money).sort(), ["contribution", "fees", "id", "latest_deadline_block", "price", "salt", "v"]);
  assert.equal(money.salt, "m");
  assert.equal(rest.salt, "r");
  assert.equal(rest.price, undefined);
  assert.equal(rest.money_salt, undefined);
  const c = termsCommitment(terms);
  assert.equal(combineParts(commitment(money), commitment(rest)), c);
  assert.notEqual(termsCommitment({ ...terms, title: "eleven" }), c);
  assert.notEqual(termsCommitment({ ...terms, price: { amount: "60.00", currency: "USD" } }), c);
  assert.equal(c, "sha256:fac62a8e53eb065fdd101ee8e2f239d826b73ce96875fbef3dbcdd526ed574ce");
});
