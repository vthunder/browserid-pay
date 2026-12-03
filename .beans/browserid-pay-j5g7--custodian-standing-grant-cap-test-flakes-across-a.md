---
# browserid-pay-j5g7
title: 'custodian: standing-grant cap test flakes across a second boundary (window anchored at each warrant''s iat)'
status: completed
type: bug
priority: normal
created_at: 2026-12-01T14:58:10Z
updated_at: 2026-12-03T18:01:22Z
---

escrow::tests::a_standing_grant_covers_many_agreements_until_its_cap_runs_out failed once in CI on 2026-12-01 (release run for 162fc64; passed on re-run and 6/6 locally).

Cause: lock() measures the cap window from db::window_start(pc.iat, ...), i.e. the iat of the warrant in THIS presentation, while warrant_key is status uri#idx. The test mints a fresh warrant per lock (same idx, iat = now). If a second ticks between lock 2 and minting warrant 3, window_from > the earlier locked_at, locked_since() returns 0 and the third lock passes.

Two questions:
- [x] Test: mint the warrant once and reuse it across the three presentations (deterministic).
- [x] Semantics: a re-issued warrant under the same status idx restarts the window from its own iat. Only the grantor can re-issue, so it is not a bypass by the agent, but decide whether the window should anchor on the first iat seen for the warrant_key instead.

## Test fixed (2026-12-03)

The test now mints the warrant once and presents it for all three locks. Verified by forcing a 1.1s gap before the third lock: the old test fails deterministically, the new one passes. The semantics question stays open for Dan.

## Helper-level determinism (2026-12-03, branch fix/flaky-tests)

The custodian test helpers now pin every test warrant's iat (escrow::tests::pinned_warrant / test_iat, also used by pay.rs), so no test that does several cap-checked operations on one status idx can drift across a second boundary, whether it mints once or per call. Proved by temporarily inserting 1.1s sleeps with a fresh mint per operation in the cap-accumulating escrow and pay tests: 3/3 pass pinned, 3/3 fail unpinned. Production code and the window semantics are unchanged; the semantics item above stays open. See browserid-pay-bhry for the flaky-test sweep.

## Summary of Changes

Decision (Dan, 2026-12-03): option B, anchor on the first issue. Db::window_anchor returns the earliest iat seen for the warrant key (status uri#idx); escrow lock and pay measure the cap window from it, and upsert_warrant keeps iat = MIN(stored, presented), so the dashboard and enforcement agree. A re-issued warrant (renewal, or the same grant approved again) continues the same budget cycle; more budget means approving a different cap, which gets its own idx. Test: pay::tests::a_reissued_warrant_continues_the_same_budget (fails on the old anchoring).
