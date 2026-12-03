---
# browserid-pay-su5f
title: 'custodian: a fee-shifted ruling against a zero share does not balance and errors'
status: completed
type: bug
priority: normal
created_at: 2026-12-03T16:05:52Z
updated_at: 2026-12-03T18:01:22Z
---

ruling() with outcome payer + fee payee (or outcome payee + fee payer) refunded the adjudicator fee to the other party while taking min(fee, 0) = 0 from the shifted party; the settlement check refused it, so the dispute could not be settled. Found by the 2026-12-03 test review.

## Summary of Changes

The refund now equals what is actually taken from the shifted party. New test every_outcome_settles_with_every_fee_allocation covers all 9 outcome x fee combinations (fails on the old code, passes now).

Open question for Dan, not changed: fee "payer" moves the fee from the payer's share to the payee, so the payer funds it twice (the escrowed deposit is also the payer's). The test pins the current amounts.

## Follow-up (2026-12-03)

Dan: fee "payer" should work like "escrow" (the payer funded the escrowed fee, so shifting it onto the payer's share made them pay twice). Done: "payer" now settles exactly like "escrow"; spec line in docs/specs/agreement-v1.md updated; test amounts updated.
