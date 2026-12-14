---
# browserid-pay-s85k
title: Agreement writes name their Owner (daemon has no signer-key fallback)
status: completed
type: bug
created_at: 2026-12-14T10:30:04Z
updated_at: 2026-12-14T10:30:04Z
---

First deal, 2026-12-14: Scout's propose was refused by the daemon: 'no owner: a write must name an Owner or Creator that is a name or an email (no signer-key fallback)' (sbo Q6 / sbo-yd72). Agreements.post set Owner only when a caller passed one; forum writes did, agreement writes did not. MemoryChain accepted unnamed writes, so no test noticed.

## Summary of Changes
- Agreements.post: Owner defaults to the agent (this.email), the one acting; the ledger records the person as grantor from the presentation.
- MemoryChain.submit refuses a write naming neither Owner nor Creator, and one whose Owner is not who the presentation speaks for (44 tests fail on the old code).
- @browserid-ng/agreements 0.2.3.
