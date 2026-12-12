---
# browserid-pay-mx11
title: Agents connect to their manager (Dulybound) from the SDK and MCP server
status: completed
type: feature
created_at: 2026-12-12T23:17:07Z
updated_at: 2026-12-12T23:17:07Z
---

The Dulybound plan had the agent tools learn the connect call in stage 3; they never did, so no agent could connect.

- [x] SDK: startConnect / checkConnect / pollConnect / refreshCredentials / fromCredentials (src/connect.mjs), typed, tested (fake manager), probed against staging (pending; a wrong key is refused 403)
- [x] MCP: `connect` tool (two-phase: link + code, then finish; saves identity, manager and refresh URL); renewGrant refreshes managed grants through the manager
- [x] READMEs; 0.2.0

## Summary of Changes

See the checklist. The done path is first exercised by the production test run.
