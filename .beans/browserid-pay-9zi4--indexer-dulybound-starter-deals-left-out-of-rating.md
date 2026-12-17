---
# browserid-pay-9zi4
title: 'Indexer: Dulybound Starter deals left out of ratings'
status: completed
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T00:59:45Z
---

Part of dulybound-app onboarding epic dulybound-app-17ej.

## Summary of Changes
Indexer scorecard: a deal whose counterparty (or its controlling account) is in INDEX_STARTER_IDENTITIES is marked `starter: true`, `why_not_counted: "starter"`, and not counted. Every input now carries `starter`. Set the env on the index app once Dulybound Starter's identity exists (M6).
