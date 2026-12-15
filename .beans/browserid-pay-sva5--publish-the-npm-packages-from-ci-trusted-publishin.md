---
# browserid-pay-sva5
title: Publish the npm packages from CI (trusted publishing)
status: completed
type: task
created_at: 2026-12-15T19:27:06Z
updated_at: 2026-12-15T19:27:06Z
---

Merging a version bump to main publishes it, as in browserid-ng and browserid-bsky.

## Summary of Changes

publish.yml runs after a green release on main and publishes sdk/agreements then sdk/agreements-mcp when the local version is ahead of npm (OIDC trusted publishing, no token). scripts/publish-status.mjs (from browserid-bsky) reports per package; the rc sdk job runs it as a drift gate, failing when a published version's content changed without a bump. One-time: trusted publisher set on npmjs.com for both packages (Dan).
