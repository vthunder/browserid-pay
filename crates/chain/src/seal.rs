//! Sealing keys: private material is sealed to a key its reader publishes.
//! The adjudicator publishes one for the terms and opened deliveries it is
//! sent; the paymaster publishes one for its copy of a ruling; the parties'
//! copy of a ruling is sealed to a key both derive from the terms
//! (`chain::ruling`).
//!
//! Scheme **`sealed-mlkem768-v1`** (docs/specs/agreement-v1.md, "Sealed
//! material"; JS reference: `sdk/agreements/src/seal.mjs`):
//!   (kct, shared) = ML-KEM-768.Encaps(rpk)        kct is 1088 bytes
//!   key    = HKDF-SHA256(ikm = shared, salt = kct ‖ rpk, info = "agreement.v1 seal", 32 bytes)
//!   ct     = ChaCha20-Poly1305(key, nonce = 12 zero bytes, aad = kct, plaintext) ‖ tag
//!   sealed = base64url(kct ‖ ct)
//! A listing publishes `sealing_key` = base64url of the raw 1184-byte
//! ML-KEM-768 encapsulation key. The secret is the 64-byte FIPS 203 seed
//! (d ‖ z).

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use ml_kem::kem::{Decapsulate, Encapsulate};
use ml_kem::{Ciphertext, Encoded, EncodedSizeUser, KemCore, MlKem768, B32};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const SCHEME: &str = "sealed-mlkem768-v1";
const INFO: &[u8] = b"agreement.v1 seal";
const EK_LEN: usize = 1184;
const KCT_LEN: usize = 1088;
/// A sealing key's secret: the FIPS 203 seed (d ‖ z).
pub const SEED_LEN: usize = 64;

type Dk = <MlKem768 as KemCore>::DecapsulationKey;
type Ek = <MlKem768 as KemCore>::EncapsulationKey;

pub struct SealKey {
    dk: Dk,
    /// The raw encapsulation key, as published.
    rpk: Vec<u8>,
}

fn derive_key(shared: &[u8], kct: &[u8], rpk: &[u8]) -> [u8; 32] {
    let salt = [kct, rpk].concat();
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut key = [0u8; 32];
    hk.expand(INFO, &mut key).expect("32 bytes is a valid HKDF length");
    key
}

impl SealKey {
    /// Load from `path`, generating (mode 600) on first use. A key file of
    /// another scheme (the X25519 one from before protocol v2) is replaced:
    /// nothing sealed to it can be on the new chain.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
            if v["scheme"] == SCHEME {
                let raw = B64.decode(v["secret"].as_str().context("seal key file: no `secret`")?)?;
                let arr: [u8; SEED_LEN] = raw.as_slice().try_into().map_err(|_| anyhow!("seal key must be {SEED_LEN} bytes"))?;
                return Ok(Self::from_secret(arr));
            }
            tracing::warn!(path = %path.display(), "seal key file is not {SCHEME}; generating a new key");
        }
        let mut seed = [0u8; SEED_LEN];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut seed);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(&serde_json::json!({ "scheme": SCHEME, "secret": B64.encode(seed) }))?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self::from_secret(seed))
    }

    /// From the 64-byte seed (d ‖ z).
    pub fn from_secret(seed: [u8; SEED_LEN]) -> Self {
        let d: B32 = <[u8; 32]>::try_from(&seed[..32]).expect("32 bytes").into();
        let z: B32 = <[u8; 32]>::try_from(&seed[32..]).expect("32 bytes").into();
        let (dk, ek) = MlKem768::generate_deterministic(&d, &z);
        Self { dk, rpk: ek.as_bytes().to_vec() }
    }

    /// base64url public key, as published in `sealing_key`.
    pub fn public_b64(&self) -> String {
        B64.encode(&self.rpk)
    }

    /// The id a sealer names this key by: `sha256:` + hex over the raw key.
    pub fn key_id(&self) -> String {
        format!("sha256:{}", hex::encode(Sha256::digest(&self.rpk)))
    }

    pub fn unseal(&self, sealed_b64: &str) -> Result<Vec<u8>> {
        let bytes = B64.decode(sealed_b64.trim()).context("sealed: bad base64url")?;
        if bytes.len() < KCT_LEN + 16 {
            anyhow::bail!("sealed: too short");
        }
        let (kct, ct) = bytes.split_at(KCT_LEN);
        let kct_arr = Ciphertext::<MlKem768>::try_from(kct).map_err(|_| anyhow!("sealed: bad encapsulation"))?;
        // Decapsulation never fails: a wrong or altered encapsulation gives
        // an unrelated secret, and the AEAD below rejects it.
        let shared = self.dk.decapsulate(&kct_arr).map_err(|_| anyhow!("sealed: cannot unseal with this key"))?;
        let key = derive_key(&shared, kct, &self.rpk);
        let cipher = ChaCha20Poly1305::new((&key).into());
        cipher
            .decrypt(Nonce::from_slice(&[0u8; 12]), Payload { msg: ct, aad: kct })
            .map_err(|_| anyhow!("sealed: cannot unseal with this key"))
    }
}

/// The id of a published `sealing_key` (see [`SealKey::key_id`]).
pub fn key_id_of(public_b64: &str) -> Result<String> {
    let rpk = B64.decode(public_b64.trim()).context("sealing_key: bad base64url")?;
    if rpk.len() != EK_LEN {
        anyhow::bail!("sealing_key must be {EK_LEN} bytes");
    }
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&rpk))))
}

/// Seal `plaintext` to a published `sealing_key` (what an SDK does).
pub fn seal_to(public_b64: &str, plaintext: &[u8]) -> Result<String> {
    let rpk = B64.decode(public_b64.trim()).context("sealing_key: bad base64url")?;
    if rpk.len() != EK_LEN {
        anyhow::bail!("sealing_key must be {EK_LEN} bytes");
    }
    let ek = Ek::from_bytes(&Encoded::<Ek>::try_from(rpk.as_slice()).map_err(|_| anyhow!("sealing_key must be {EK_LEN} bytes"))?);
    let (kct, shared) = ek.encapsulate(&mut rand::thread_rng()).map_err(|_| anyhow!("seal failed"))?;
    let key = derive_key(&shared, &kct, &rpk);
    let cipher = ChaCha20Poly1305::new((&key).into());
    let ct = cipher
        .encrypt(Nonce::from_slice(&[0u8; 12]), Payload { msg: plaintext, aad: &kct })
        .map_err(|_| anyhow!("seal failed"))?;
    let mut out = kct.to_vec();
    out.extend_from_slice(&ct);
    Ok(B64.encode(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trip_and_wrong_key() {
        let k = SealKey::from_secret([7u8; 64]);
        let sealed = seal_to(&k.public_b64(), b"{\"price\":1}").unwrap();
        assert_eq!(k.unseal(&sealed).unwrap(), b"{\"price\":1}");
        let other = SealKey::from_secret([9u8; 64]);
        assert!(other.unseal(&sealed).is_err());
        assert!(k.unseal("not-base64!!").is_err());
        // A changed encapsulation, and a changed ciphertext, both fail.
        for i in [40, KCT_LEN + 2] {
            let mut raw = B64.decode(&sealed).unwrap();
            raw[i] ^= 1;
            assert!(k.unseal(&B64.encode(raw)).is_err());
        }
        assert!(seal_to(&B64.encode([0u8; 32]), b"x").is_err());
        assert_eq!(key_id_of(&k.public_b64()).unwrap(), k.key_id());
        assert!(k.key_id().starts_with("sha256:") && k.key_id() != other.key_id());
    }

    /// The vector the JS SDK made (`sdk/agreements/test/fixtures`): same
    /// seed, same published key, and its sealed box opens here.
    #[test]
    fn opens_what_the_sdk_sealed() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../sdk/agreements/test/fixtures/sealed-mlkem768-v1.json")).unwrap();
        assert_eq!(v["scheme"], SCHEME);
        let seed: [u8; SEED_LEN] = B64.decode(v["secret"].as_str().unwrap()).unwrap().try_into().unwrap();
        let k = SealKey::from_secret(seed);
        assert_eq!(k.public_b64(), v["sealing_key"].as_str().unwrap());
        assert_eq!(k.unseal(v["sealed"].as_str().unwrap()).unwrap(), v["plaintext"].as_str().unwrap().as_bytes());
    }

    #[test]
    fn persists_and_reloads() {
        // Unique per run (a pid alone is reused across runs, so a dir left by
        // a crashed run could be loaded instead of created), and removed on
        // drop so a failing assert does not leave it behind.
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let dir = Cleanup(std::env::temp_dir().join(format!("judge-seal-{}-{}", std::process::id(), rand::random::<u64>())));
        let p = dir.0.join("seal.json");
        assert!(!p.exists());
        let a = SealKey::load_or_create(&p).unwrap();
        assert!(p.exists(), "created on first load");
        let b = SealKey::load_or_create(&p).unwrap();
        assert_eq!(a.public_b64(), b.public_b64());
    }
}
