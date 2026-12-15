---
# browserid-pay-jfut
title: 'Judge and indexer: agreement.v2 (open on approved, fee to the losing side, v2 states, reputation v3)'
status: completed
type: task
priority: normal
created_at: 2026-12-15T14:53:16Z
updated_at: 2026-12-15T15:18:23Z
parent: browserid-pay-9d53
---

- [x] judge opens v2 on approved; ruling fee names the side ruled against
- [x] indexer reads v2 proposals and paymaster entries, derives states incl. missed delivery
- [x] reputation: paid deals, paid on time, open debts, missed deliveries, value band headline

## Summary of Changes

Built on pac-index, merged into pay-at-completion (not released). Judge opens v2 cases on approved, fee to the losing side, no paymaster account setup. Indexer: v2 states and clock fields, value_band/currency on rows from paid/unpaid, reputation v3 with promptness and headline {completed, paid_on_time_pct, usual_band}. Indexer delivery rule uses record order (f555ce1). Judge 28, indexer 55 tests pass. Left: the unused per-paymaster login grant at judge provisioning (JUDGE_PAYMASTERS).
