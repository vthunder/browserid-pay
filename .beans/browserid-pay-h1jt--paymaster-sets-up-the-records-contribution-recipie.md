---
# browserid-pay-h1jt
title: Paymaster sets up the record's contribution recipient on first use
status: completed
type: bug
created_at: 2026-12-14T11:20:08Z
updated_at: 2026-12-14T11:20:08Z
---

First deal, 2026-12-14: commit refused with recipient_not_set_up for fund@dsp.fyi, the recipient /sys/contribution names. A fund has nobody to sign in for it, and setup should not be a manual step.

## Summary of Changes
- recipient_payable: a recipient without an account is set up (can_be_paid) when it is the recipient of the confirmed /sys/contribution entry, which only the system key writes. Any other recipient still has to set up an account.
- Test: refused while /sys/contribution is absent, pending, or names someone else; set up and committed once it names the fund.
