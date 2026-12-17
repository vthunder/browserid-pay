---
# browserid-pay-rav1
title: 'M1: agreements-mcp as a library (createAgreementsServer)'
status: completed
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T00:44:23Z
---

Part of dulybound-app onboarding epic dulybound-app-17ej. Per-instance identity/state/wait memory; stdio command unchanged; hosted option drops connect/identity setup; two-agents-in-one-process test. 0.5.0.

## Summary of Changes
agreements-mcp 0.5.0: lib.mjs exports createAgreementsServer({ env, hosted }); everything the server kept at module level (identity, state folder, wait memory, cursors) is per instance. server.mjs is the same stdio command. hosted: no connect tool; the guide says the person approves on Dulybound. New test: two agents in one process keep separate goals; hosted agent has no connect.
