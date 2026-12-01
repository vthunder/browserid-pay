---
# browserid-pay-ebst
title: Custody-free escrow and co-signed budgets
status: draft
type: feature
priority: normal
created_at: 2026-11-05T12:58:27Z
updated_at: 2026-11-05T13:04:09Z
---

Design draft: docs/plans/2026-11-05-custody-free-agreements-design-draft.md. Exploration only, nothing built. Escrow on a rail released by payer/adjudicator signatures with SBO canonical; budgets enforced by a policy co-signer. Master agreements and vouchers split out to browserid-pay-a0xz.

## Next
- [ ] Decide where the co-signer lives (separate service vs broker API)
- [ ] Decide first rail: check Aztec status, ask Avail about Nightshade
- [ ] Specify escrow descriptor, settlement keys and lock evidence against agreement-v1
- [ ] Prototype the co-signer from the custodian's cap code on one rail
