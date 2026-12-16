---
# browserid-pay-9opg
title: Waits miss an entry confirmed just before them, and wake on the agent's own entries
status: completed
type: bug
created_at: 2026-12-16T11:26:16Z
updated_at: 2026-12-16T11:26:16Z
---

Dan's 2026-12-16 run: next_step told Scout the delivery wasn't confirmed yet; it was confirmed seconds later, before Scout's await_change took its starting point, so the wait never woke. Glossa was woken by its own delivery being confirmed, reported as 'the other side's entry'.

## Summary of Changes
- agreements 0.3.2: chainFingerprint leaves out the agent's own place (test added).
- agreements-mcp 0.4.4: next_step records the fingerprint before answering; await_change returns at once if the record moved since then (within 10 minutes).
