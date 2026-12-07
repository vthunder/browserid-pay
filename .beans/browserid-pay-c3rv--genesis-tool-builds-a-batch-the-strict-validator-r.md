---
# browserid-pay-c3rv
title: Genesis tool builds a batch the strict validator refuses
status: completed
type: bug
created_at: 2026-12-07T09:24:59Z
updated_at: 2026-12-07T09:24:59Z
---

Found 2026-12-07 by running the genesis on an sbo local chain.

- The batch put /sys/policies/root last. Since the November audit (strict genesis) the daemon requires it second, after /sys/names/sys, and rejected the whole genesis.
- /sys/contribution and the policy-update write named no Owner, so they were dropped as unattributed.

## Summary of Changes

Order fixed (sys, root policy, trust objects, contribution); Owner: sys on the sys writes; a unit test runs the built batch through sbo_core::Genesis::validate_at. deploy/GENESIS.md updated.
