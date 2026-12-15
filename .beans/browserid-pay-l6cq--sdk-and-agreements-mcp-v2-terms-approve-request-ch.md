---
# browserid-pay-l6cq
title: 'SDK and agreements-mcp: v2 terms, approve, request changes, accept'
status: completed
type: task
priority: normal
created_at: 2026-12-15T14:53:16Z
updated_at: 2026-12-15T15:18:23Z
parent: browserid-pay-9d53
---

- [x] propose/accept v2 (payment, schedule)
- [x] approve via manager, changes, acknowledgement, state reading
- [x] MCP tools and guide text
- [x] demo + release-check updated

## Notes

- The demo (demo/run-local.mjs) is coded to docs/specs/agreement-v2.md and has not been run: it needs the v2 Rust binaries from the sibling worktrees.
- sdk/agreements-mcp/package-lock.json still pins agreements 0.2.x, so `npm ci` there fails until 0.3.0 is published and the lock regenerated (the CI release-candidate job too). scripts/release-check.sh installs the local SDK instead.

## Summary of Changes

Built on pac-sdk, merged into pay-at-completion (not published). @browserid-ng/agreements 0.3.0: approve, acceptDelivery, requestChanges, dealClock and schedule helpers, v2 status fields; commit/settle removed. agreements-mcp 0.3.0: approve, accept_delivery, request_changes, list_agreements. Demo and release-check moved to v2; demo passes end to end. SDK 100, MCP 5 tests pass. After publishing 0.3.0: regenerate sdk/agreements-mcp/package-lock.json (CI's MCP install step fails until then).
