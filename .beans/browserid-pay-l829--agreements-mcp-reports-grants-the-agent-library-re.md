---
# browserid-pay-l829
title: agreements-mcp reports grants the agent library refuses
status: completed
type: bug
created_at: 2026-12-14T00:32:29Z
updated_at: 2026-12-14T00:32:29Z
---

Glossa (2026-12-14): loadAgent swallowed addStoredGrant errors, so an agent holding a v1 manager grant looked idle (next_step: none) and then asked its person for relay grants only its manager can give.

## Summary of Changes
- loadGrant records each refused grant (audience, reason) and logs it; used at load, refresh and renewal.
- While any is refused, every tool answer carries grants_not_loaded (a list answer is wrapped as result), and every error names them.
- A managed agent with no usable relay grant gets an error pointing at its manager instead of a consent card.
- test/grants.test.mjs: a managed bundle with a v1 manager grant; fails on the old server.
- agreements-mcp 0.2.2.
