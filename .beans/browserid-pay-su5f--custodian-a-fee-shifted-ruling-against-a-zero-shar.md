---
# browserid-pay-su5f
title: 'custodian: a fee-shifted ruling against a zero share does not balance and errors'
status: completed
type: bug
created_at: 2026-12-03T16:05:52Z
updated_at: 2026-12-03T16:05:52Z
---

ruling() with outcome payer + fee payee (or outcome payee + fee payer) refunded the adjudicator fee to the other party while taking min(fee, 0) = 0 from the shifted party; the settlement check refused it, so the dispute could not be settled. Found by the 2026-12-03 test review.

## Summary of Changes

The refund now equals what is actually taken from the shifted party. New test every_outcome_settles_with_every_fee_allocation covers all 9 outcome x fee combinations (fails on the old code, passes now).

Open question for Dan, not changed: fee "payer" moves the fee from the payer's share to the payee, so the payer funds it twice (the escrowed deposit is also the payer's). The test pins the current amounts.
