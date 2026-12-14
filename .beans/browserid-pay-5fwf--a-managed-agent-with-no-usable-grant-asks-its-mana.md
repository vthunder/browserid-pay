---
# browserid-pay-5fwf
title: A managed agent with no usable grant asks its manager before its person
status: completed
type: bug
created_at: 2026-12-14T00:33:33Z
updated_at: 2026-12-14T00:33:33Z
---

2026-12-14, with browserid-pay-l829: Agreements.managedGrant returned false when no managed grant was held (lost, expired, refused on load), and the caller then raised a consent card for the person, who cannot give a managed grant.

## Summary of Changes
- managedGrant: with a renewGrant hook and nothing held, ask the manager first; null from the manager means carry on as an ordinary agent.
- Test in managed.test.mjs (fails on the old code).
- @browserid-ng/agreements 0.2.1 (agreements-mcp's ^0.2.0 picks it up on a fresh npx install).
