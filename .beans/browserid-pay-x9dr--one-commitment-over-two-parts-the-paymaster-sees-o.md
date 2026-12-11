---
# browserid-pay-x9dr
title: 'One commitment over two parts: the paymaster sees only the money part of the terms'
status: completed
type: feature
priority: normal
created_at: 2026-12-11T15:56:59Z
updated_at: 2026-12-11T15:59:58Z
---

Decided 2026-12-11 (Dan) from docs/plans/2026-12-11-paymaster-interface-design-draft.md, 'One commitment, two parts'. Today the paymaster takes the payer's word for price, fees and deadline at lock; nothing ties them to the commitment.

- [x] agreement-v1 spec: two-part commitment
- [x] SDK: commitment, propose, accept, lock
- [x] paymaster: lock checks the money part against the proposal's commitment
- [x] judge: same commitment function
- [x] tests and make demo-local green

## Summary of Changes

- Terms stay one flat object with a second salt (`money_salt`) and an explicit `latest_deadline_block`. The commitment is one hash over the hashes of the money part and the rest (crates/chain/src/terms.rs, sdk/agreements/src/jcs.mjs; a pinned value is asserted in both).
- Lock takes `money` and `rest_hash` in place of price, fees, contribution and latest_deadline_block, and refuses with `terms_mismatch` unless they hash to the proposal's commitment and agree with the proposal's clear fees and contribution. A public proposal is locked from the terms on the ledger.
- The SDK derives money_salt from salt (so a resumed proposal needs one value), and accept checks the stated deadline and the clear fees and contribution against the terms.
- Not released; a format change for agreements (none exist on the live record).
