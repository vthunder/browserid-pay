---
# browserid-pay-l6cq
title: 'SDK and agreements-mcp: v2 terms, approve, request changes, accept'
status: in-progress
type: task
created_at: 2026-12-15T14:53:16Z
updated_at: 2026-12-15T14:53:16Z
parent: browserid-pay-9d53
---

- [x] propose/accept v2 (payment, schedule)
- [x] approve via manager, changes, acknowledgement, state reading
- [x] MCP tools and guide text
- [x] demo + release-check updated

## Notes

- The demo (demo/run-local.mjs) is coded to docs/specs/agreement-v2.md and has not been run: it needs the v2 Rust binaries from the sibling worktrees.
- sdk/agreements-mcp/package-lock.json still pins agreements 0.2.x, so `npm ci` there fails until 0.3.0 is published and the lock regenerated (the CI release-candidate job too). scripts/release-check.sh installs the local SDK instead.
