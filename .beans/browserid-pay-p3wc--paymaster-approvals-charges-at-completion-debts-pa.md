---
# browserid-pay-p3wc
title: 'Paymaster: approvals, charges at completion, debts, pay:charge/read/fund'
status: completed
type: task
priority: normal
created_at: 2026-12-15T14:53:16Z
updated_at: 2026-12-15T15:18:23Z
parent: browserid-pay-9d53
---

agreement-v2.md: /api/approve, deal clock in look + timer, paid/failed/unpaid/settled entries, holds on test credit, card_fee, deal limit, open_debt, status needs, /api/accounts/fund; retire setup page, ledger UI, commit for new deals; listing v3. Old v1 escrow rows keep settling.
- [x] approve route and checks
- [x] deal clock (look + timer)
- [x] charges, failures, debts
- [x] status + fund
- [x] retire setup/ledger UI
- [x] listing v3 + genesis

## Summary of Changes

Built on pac-paymaster, merged into pay-at-completion (not released). /api/approve with checks 1–10, holds on test credit, the deal clock, charges at completion with card fee and adjudicator-fee bearer, failed → unpaid → paid(late) → settled, deal limit, open-debt refusal, ceiling backstop; /api/commit answers 410 escrow_retired; setup page, ledger, login/me/deposit removed; listing v3 (holds, card_fee, deal_limit, test_credit); paid entry carries value_band and currency. Clock and dispute lookup use record order (f555ce1). 67 tests pass; the local demo runs end to end.
