---
# browserid-pay-bhry
title: 'Latent flaky tests: wall-clock warrant iat, 1s judge poll, temp dirs, fixed port, one-budget two-budgets test'
status: completed
type: bug
priority: normal
created_at: 2026-12-03T16:10:42Z
updated_at: 2026-12-03T16:10:42Z
---

A review found tests that could fail on timing or environment rather than on behavior.

- [x] custodian escrow.rs / pay.rs helpers mint each warrant with iat = now; the cap window is anchored at the presented warrant's iat, so cap accumulation across mints on one status idx breaks when a second ticks (j5g7)
- [x] judge `counterparty_reveals_then_the_judge_rules` waits only 1s (50x20ms) for a ruling made by a spawned task
- [x] judge test `app()` creates a temp dir per test that is never removed; seal.rs `persists_and_reloads` uses a pid-only dir (reused across runs) removed only on success
- [x] `min_reputation_gates_the_lock` assumes nothing listens on 127.0.0.1:9
- [x] pay.rs `two_warrants_are_two_budgets` always used status idx 7, so it only exercised one budget

## Summary of Changes

- escrow.rs tests: `pinned_warrant` re-signs the `create_v2` warrant with iat pinned to a per-binary `test_iat()` (exp = iat + validity); `presentation()` (and so `lock_req`, `standing_lock_req`, `register_payee`) uses it. The tests module is `pub(crate)` so pay.rs shares the helper. No production code or window semantics changed (the semantics question stays open on j5g7).
- pay.rs tests: `presentation_at(.., idx)`; `two_warrants_are_two_budgets` now spends out idx 7, then shows idx 8 still has its full cap, two warrant rows, and 2.00 debited in total.
- judge main.rs: the ruling wait is a 10s deadline loop. The test `app()` no longer creates a data dir (test apps persist nothing: cases in memory, fixed seal secret, identity set in memory), so nothing leaks.
- judge seal.rs: unique pid+random dir with a Drop guard, so it is removed even when an assert fails; also asserts the file is created on first load.
- escrow.rs: the unreachable indexer is a port the OS handed out from a bound-then-dropped listener, not :9.

Verification: temporarily minting a fresh warrant per operation with 1.1s sleeps between cap-checked operations (standing-grant cap test, pays_within_cap, two_warrants): 3/3 pass with the pinned iat, 3/3 fail with iat = now. Full workspace: chain 5, custodian 30, indexer 14, judge 13, relay 5, all passing; no new judge temp dirs after the run.
