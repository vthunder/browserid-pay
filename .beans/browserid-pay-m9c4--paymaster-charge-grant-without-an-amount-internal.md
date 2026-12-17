---
# browserid-pay-m9c4
title: 'Paymaster: charge grant without an amount, internal per-person cap'
status: completed
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T00:59:06Z
---

Part of dulybound-app onboarding epic dulybound-app-17ej. Accept pay:charge with no cap; refuse charges past an internal per-person monthly cap the paymaster sets (backstop if Dulybound is breached).

## Summary of Changes
Caller::charge_ceiling: a pay:charge with no cap (bare, or parameterized without cap) is held to PAY_CHARGE_CAP (default 200.00) per calendar month, in the deployment's currency; status reports it with "internal": true. approve and status use it; v1 pay:commit stays strict. Tests: bare grant approves three 56.00 holds, refuses the fourth; status shape.
