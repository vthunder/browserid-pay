// Sealed terms for the adjudicator — "sealed-mlkem768-v1" (docs/specs/agreement-v1.md):
//   (kct, shared) = ML-KEM-768.Encaps(rpk)            kct is 1088 bytes
//   key = HKDF-SHA256(ikm = shared, salt = kct || rpk, info = "agreement.v1 seal", 32)
//   ct  = ChaCha20-Poly1305(key, nonce = 12 zero bytes, aad = kct, plaintext) || tag(16)
//   sealed = base64url(kct || ct)
// The key is single-use (fresh encapsulation per seal), so the zero nonce is safe.
// Anonymous sender; recipient = the adjudicator's published `sealing_key`
// (base64url of the raw 1184-byte ML-KEM-768 encapsulation key). The secret
// key is the 64-byte FIPS 203 seed (d || z), base64url.
import {
  createCipheriv, createDecipheriv, createPrivateKey, createPublicKey, decapsulate, encapsulate,
  hkdfSync, randomBytes,
} from "node:crypto";

const EK_LEN = 1184;
const KCT_LEN = 1088;
const SEED_LEN = 64;
// DER wrappers for id-alg-ml-kem-768 (2.16.840.1.101.3.4.4.2): SubjectPublicKeyInfo
// around the raw key, and PKCS#8 around the seed-only private key form.
const SPKI_PREFIX = Buffer.from("308204b2300b0609608648016503040402038204a100", "hex");
const PKCS8_SEED_PREFIX = Buffer.from("3054020100300b060960864801650304040204428040", "hex");
const INFO = Buffer.from("agreement.v1 seal");
const b64u = (b) => Buffer.from(b).toString("base64url");

const pubObj = (raw) => createPublicKey({ key: Buffer.concat([SPKI_PREFIX, raw]), format: "der", type: "spki" });
const privObj = (seed) => createPrivateKey({ key: Buffer.concat([PKCS8_SEED_PREFIX, seed]), format: "der", type: "pkcs8" });
const rawPub = (keyObj) => keyObj.export({ format: "der", type: "spki" }).subarray(-EK_LEN);

/** A sealing key pair. `seed` (64 bytes) is for tests and fixed vectors only. */
export function generateSealingKey(seed = randomBytes(SEED_LEN)) {
  if (seed.length !== SEED_LEN) throw new Error(`sealing seed must be ${SEED_LEN} bytes`);
  return { publicKey: b64u(rawPub(createPublicKey(privObj(seed)))), secretKey: b64u(seed) };
}

function derive(shared, kct, rpk) {
  return Buffer.from(hkdfSync("sha256", shared, Buffer.concat([kct, rpk]), INFO, 32));
}

/** Seal `plaintext` (string | Buffer) to `recipientPublicKeyB64`. */
export function seal(plaintext, recipientPublicKeyB64) {
  const rpk = Buffer.from(recipientPublicKeyB64, "base64url");
  if (rpk.length !== EK_LEN) throw new Error(`sealing key must be ${EK_LEN} bytes`);
  const { sharedKey, ciphertext: kct } = encapsulate(pubObj(rpk));
  const key = derive(sharedKey, kct, rpk);
  const c = createCipheriv("chacha20-poly1305", key, Buffer.alloc(12), { authTagLength: 16 });
  c.setAAD(kct);
  const ct = Buffer.concat([c.update(Buffer.from(plaintext)), c.final(), c.getAuthTag()]);
  return b64u(Buffer.concat([kct, ct]));
}

/** Open a sealed box with the recipient's secret key. Returns a Buffer. */
export function open(sealedB64u, recipientSecretKeyB64) {
  const blob = Buffer.from(sealedB64u, "base64url");
  if (blob.length < KCT_LEN + 16) throw new Error("sealed box too short");
  const kct = blob.subarray(0, KCT_LEN);
  const body = blob.subarray(KCT_LEN, blob.length - 16);
  const tag = blob.subarray(blob.length - 16);
  const seed = Buffer.from(recipientSecretKeyB64, "base64url");
  if (seed.length !== SEED_LEN) throw new Error(`sealing secret must be ${SEED_LEN} bytes`);
  const priv = privObj(seed);
  const rpk = rawPub(createPublicKey(priv));
  const key = derive(decapsulate(priv, kct), kct, rpk);
  const d = createDecipheriv("chacha20-poly1305", key, Buffer.alloc(12), { authTagLength: 16 });
  d.setAAD(kct);
  d.setAuthTag(tag);
  return Buffer.concat([d.update(body), d.final()]);
}
