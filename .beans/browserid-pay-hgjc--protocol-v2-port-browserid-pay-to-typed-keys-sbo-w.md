---
# browserid-pay-hgjc
title: 'Protocol v2: port browserid-pay to typed keys, sbo wire 0.6, ML-KEM sealed terms (branch v2)'
status: in-progress
type: feature
created_at: 2026-12-07T00:39:15Z
updated_at: 2026-12-07T00:39:15Z
---

Build plan stage 4 (browserid-ng docs/plans/2026-12-06-key-agility-build-plan.md). Local branch v2; path dependencies on ../browserid-ng and ../sbo (v2 branches) until those can be pinned by rev.

- [x] Rust workspace on v2 crates; compiles; tests pass
- [x] Envelope and label changes; indexer scorecards on a typed key
- [x] Sealed terms on ML-KEM-768 (replaces x25519)
- [x] SDKs (sdk/agreements, sdk/agreements-mcp) and demo
- [x] New genesis tooling (attester and bar anchors)
- [ ] Dockerfiles / deploy pins (needs pushed revs)

## State 2026-12-07

Done on local branch `v2` (not pushed). Rust: 69 tests pass. `sdk/agreements`:
48 pass. `make demo-local` passes end to end (three contracts, ruling, signed
scorecard).

- Scorecards: JWS `alg` is the key's (`ML-DSA-44`), `kid` is the key id, and
  verification rejects a header that disagrees with the key. The key document
  carries a typed `public_key` and no `alg` field.
- Sealing: `sealed-mlkem768-v1`. Shared vector at
  `sdk/agreements/test/fixtures/`, checked by the SDK and by the judge.
- Indexer scorecard key and judge seal key files of the old kind are replaced
  with a warning on first boot.
- `dsp-genesis`: `--attester-key`, pins the bar; `dnssec-refresh` and
  `--daemon/--no-dnssec` are gone (the daemon refreshes evidence at submit).
- SDK: `pubkeyHex(raw)` became `chainKey(typedKey)`; Node >= 24.7.

Left:
- Cargo deps are path deps on the sibling `v2` checkouts; Dockerfiles and CI
  need git revs once browserid-ng and sbo `v2` are pushed.
- `package.json` asks for `@browserid-ng/agent` ^1.0.0, which is not published;
  tests ran with the local package linked into `node_modules`. Lockfiles are
  unchanged and must be regenerated after the publish.
